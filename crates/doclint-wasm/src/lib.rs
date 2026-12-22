//! Standalone UTF-8 JSON interface for a single-threaded WebAssembly instance.

#[cfg(any(target_arch = "wasm32", test))]
mod json {
    use std::collections::BTreeMap;
    use std::collections::btree_map::Entry;
    use std::fmt;

    use doclint_core::{MemoryCheckOptions, MemorySnapshot, check_memory};
    use serde::de::{Error as _, MapAccess, Visitor};
    use serde::{Deserialize, Deserializer};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        #[serde(deserialize_with = "documents")]
        documents: BTreeMap<String, String>,
        #[serde(default)]
        assets: Vec<String>,
        #[serde(default)]
        config_toml: String,
        baseline: Option<String>,
    }

    // A normal map deserializer would silently replace the first copy of a document.
    fn documents<'de, D: Deserializer<'de>>(
        input: D,
    ) -> Result<BTreeMap<String, String>, D::Error> {
        struct Documents;

        impl<'de> Visitor<'de> for Documents {
            type Value = BTreeMap<String, String>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object mapping paths to text")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut docs = BTreeMap::new();
                while let Some(key) = map.next_key()? {
                    let Entry::Vacant(entry) = docs.entry(key) else {
                        return Err(M::Error::custom("duplicate document path"));
                    };
                    entry.insert(map.next_value()?);
                }
                Ok(docs)
            }
        }
        input.deserialize_map(Documents)
    }

    fn error(kind: &str, message: &str) -> String {
        serde_json::json!({"error": {"kind": kind, "message": message}}).to_string()
    }

    pub(super) fn response(bytes: &[u8]) -> String {
        // Serde structs also accept positional sequences. The ABI only accepts objects.
        if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
            return error("input", "expected a JSON object");
        }
        let request = match serde_json::from_slice::<Request>(bytes) {
            Ok(request) => request,
            Err(err) => return error("input", &err.to_string()),
        };
        let snapshot = MemorySnapshot {
            documents: request.documents,
            assets: request.assets,
        };
        let options = MemoryCheckOptions {
            config_toml: request.config_toml,
            baseline: request.baseline,
        };
        match check_memory(snapshot, &options) {
            Ok(report) => report
                .to_json(false)
                .unwrap_or_else(|err| error("render", &err.to_string())),
            Err(err) => error("check", &err.to_string()),
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod abi {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    // Offsets identify live allocations. Caller-supplied integers are never dereferenced.
    static BUFFERS: Mutex<BTreeMap<u32, Vec<u8>>> = Mutex::new(BTreeMap::new());

    fn register(buffers: &mut BTreeMap<u32, Vec<u8>>, bytes: Vec<u8>) -> u32 {
        let Ok(ptr) = u32::try_from(bytes.as_ptr().addr()) else {
            return 0;
        };
        buffers.insert(ptr, bytes);
        ptr
    }

    #[expect(unsafe_code, reason = "This cdylib uniquely owns the alloc export")]
    #[unsafe(no_mangle)]
    pub extern "C" fn alloc(len: u32) -> u32 {
        let Ok(mut buffers) = BUFFERS.try_lock() else {
            return 0;
        };
        let mut bytes = Vec::new();
        if len == 0 || bytes.try_reserve_exact(len as usize).is_err() {
            return 0;
        }
        bytes.resize(len as usize, 0);
        register(&mut buffers, bytes)
    }

    #[expect(unsafe_code, reason = "This cdylib uniquely owns the dealloc export")]
    #[unsafe(no_mangle)]
    pub extern "C" fn dealloc(ptr: u32, len: u32) {
        if let Ok(mut buffers) = BUFFERS.try_lock()
            && buffers.get(&ptr).is_some_and(|b| b.len() == len as usize)
        {
            buffers.remove(&ptr);
        }
    }

    #[expect(
        unsafe_code,
        reason = "This cdylib uniquely owns the check_json export"
    )]
    #[unsafe(no_mangle)]
    pub extern "C" fn check_json(ptr: u32, len: u32) -> u64 {
        let Ok(mut buffers) = BUFFERS.try_lock() else {
            return 0;
        };
        let Some(input) = buffers.get(&ptr).filter(|b| b.len() == len as usize) else {
            return 0;
        };
        let output = super::json::response(input).into_bytes();
        let Ok(size) = u32::try_from(output.len()) else {
            return 0;
        };
        let offset = register(&mut buffers, output);
        if offset == 0 {
            return 0;
        }
        (u64::from(size) << 32) | u64::from(offset)
    }
}

#[cfg(test)]
mod tests {
    use super::json::response;
    use serde_json::Value;

    fn check(bytes: &[u8]) -> Value {
        serde_json::from_str(&response(bytes)).expect("JSON response")
    }

    #[test]
    fn rejects_invalid_requests_before_checking() {
        for request in [
            &b"\xff"[..],
            b"{",
            b"{}",
            b"[{}]",
            br#"{"documents":null}"#,
            br#"{"documents":{},"documents":{}}"#,
            br#"{"documents":{"a.md":"x","a.md":"y"}}"#,
            br#"{"documents":{},"unknown":1}"#,
        ] {
            assert_eq!(check(request)["error"]["kind"], "input");
        }
        let invalid = br#"{"documents":{"../a.md":""}}"#;
        assert_eq!(check(invalid)["error"]["kind"], "check");
    }

    #[test]
    fn reports_findings_and_honors_explicit_inputs() {
        let failed = check(br#"{"documents":{"a.md":"[b](b.md)"}}"#);
        assert_eq!(failed["verdict"], "fail");
        assert_eq!(failed["findings"][0]["code"], "LNK001");
        let clean = check(br#"{"documents":{"a.md":"![b](b.png)"},"assets":["b.png"],"config_toml":"[settings]\nbaseline='missing'","baseline":""}"#);
        assert_eq!(clean["verdict"], "pass");
        assert_eq!(clean["baselined"], 0);
        assert!(clean.get("excused").is_none());
        let excused = check(br#"{"documents":{"a.md":"<!-- doclint-disable-next-line LNK001 -- built later -->\n[b](b.md)"}}"#);
        assert_eq!(
            (&excused["verdict"], &excused["excused"]),
            (&"pass".into(), &1.into())
        );
    }
}
