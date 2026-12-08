use crate::{Error, Result, STORE_DIR, store_name, valid_name};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use std::collections::BTreeMap;

const KEY_NAME: &str = "cache.nixos.org-1";
const KEY: &str = "6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=";

#[derive(Debug)]
pub(crate) struct NarInfo {
    pub path: String,
    pub url: String,
    pub compression: String,
    pub file_hash: String,
    pub file_size: u64,
    pub nar_hash: String,
    pub nar_size: u64,
    pub references: Vec<String>,
}

pub fn cache_key() -> VerifyingKey {
    // This built-in public key is covered by the signed cache fixture.
    let mut bytes = [0; 32];
    if STANDARD.decode_slice(KEY, &mut bytes) == Ok(32)
        && let Ok(key) = VerifyingKey::from_bytes(&bytes)
    {
        return key;
    }
    unreachable!("invalid built-in cache public key");
}

impl NarInfo {
    pub fn verified(text: &str, name: &str, key: &VerifyingKey) -> Result<Self> {
        let invalid = |why: &str| Error::Invalid(format!("{name}: {why}"));
        let mut fields = BTreeMap::new();
        let mut signatures = Vec::new();
        for line in text.lines() {
            let (k, v) = line
                .split_once(':')
                .ok_or_else(|| invalid("invalid narinfo line"))?;
            let v = v.strip_prefix(' ').unwrap_or(v);
            if k == "Sig" {
                signatures.push(v);
            } else if fields.insert(k, v).is_some() {
                return Err(invalid("duplicate narinfo field"));
            }
        }
        let get = |field| {
            fields
                .get(field)
                .copied()
                .ok_or_else(|| invalid(&format!("narinfo lacks {field}")))
        };
        let size = |field| {
            get(field)?
                .parse::<u64>()
                .map_err(|_| invalid(&format!("invalid {field}")))
        };
        let path = get("StorePath")?;
        if store_name(path)? != name {
            return Err(invalid("narinfo is for a different path"));
        }
        let refs: Vec<_> = fields
            .get("References")
            .copied()
            .unwrap_or_default()
            .split_whitespace()
            .collect();
        if !refs.iter().all(|r| valid_name(r)) {
            return Err(invalid("invalid reference path"));
        }
        let nar_hash = get("NarHash")?;
        let nar_size = size("NarSize")?;
        let refs = refs
            .iter()
            .map(|r| format!("{STORE_DIR}/{r}"))
            .collect::<Vec<_>>();
        let fingerprint = format!("1;{path};{nar_hash};{nar_size};{}", refs.join(","));
        let valid = signatures.iter().any(|s| {
            s.strip_prefix("cache.nixos.org-1:")
                .and_then(|s| STANDARD.decode(s).ok())
                .and_then(|s| Signature::from_slice(&s).ok())
                .is_some_and(|sig| key.verify_strict(fingerprint.as_bytes(), &sig).is_ok())
        });
        if !valid {
            return Err(invalid(&format!(
                "invalid or missing signature by {KEY_NAME}"
            )));
        }
        let url = get("URL")?;
        if !url.starts_with("nar/")
            || url.split('/').any(|part| {
                part.is_empty()
                    || part == "."
                    || part == ".."
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
            })
        {
            return Err(invalid("invalid archive URL"));
        }
        Ok(Self {
            path: path.into(),
            url: url.into(),
            compression: get("Compression")?.into(),
            file_hash: get("FileHash")?.into(),
            file_size: size("FileSize")?,
            nar_hash: nar_hash.into(),
            nar_size,
            references: refs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_cache_signature_and_rejects_changes() {
        let text = include_str!("cache-test.narinfo");
        let name = "4r0d1hm8458zz59xrh22ga2p0nkwvbpy-libunistring-1.4.2";
        let key = cache_key();
        assert!(NarInfo::verified(text, name, &key).is_ok());
        for changed in [
            text.replace("2083096", "2083097"),
            text.replace(&format!("References: {name}"), "References:"),
            text.replace(&format!("References: {name}\n"), ""),
            text.replace("cache.nixos.org-1:", "other:"),
            text.replace("URL: nar/", "URL: https://other/"),
            text.replace("URL: nar/", "URL: nar/../"),
        ] {
            assert!(NarInfo::verified(&changed, name, &key).is_err());
        }
        assert!(NarInfo::verified(text, "wrong", &key).is_err());
    }

    #[test]
    fn allows_omitted_references_line_when_signed() {
        use ed25519_dalek::{Signer, SigningKey};

        let signing = SigningKey::from_bytes(&[7; 32]);
        let key = signing.verifying_key();
        let name = "5yk9i4x442q0gi3xhjwlkmzq30m8dxmr-xgcc-16.2.0-libgcc";
        let path = format!("{STORE_DIR}/{name}");
        let nar_hash = "sha256:0000000000000000000000000000000000000000000000000000";
        let nar_size = 1234u64;
        let fingerprint = format!("1;{path};{nar_hash};{nar_size};");
        let sig = STANDARD.encode(signing.sign(fingerprint.as_bytes()).to_bytes());
        let text = format!(
            "StorePath: {path}\nURL: nar/test.nar.zst\nCompression: zstd\nFileHash: {nar_hash}\nFileSize: 100\nNarHash: {nar_hash}\nNarSize: {nar_size}\nSig: {KEY_NAME}:{sig}\n"
        );
        let Ok(info) = NarInfo::verified(&text, name, &key) else {
            panic!("expected signed narinfo without References line to verify");
        };
        assert!(info.references.is_empty());
    }
}
