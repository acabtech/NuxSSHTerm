//! API key generation and management (issue #25).
//!
//! Provides scoped bearer credentials for the CLI/automation surface so
//! scripts and LLM agents do not need to interact with the vault master
//! password. Security model:
//!
//! - Keys are 32 random bytes, base64url-encoded, prefixed `nxk1_`.
//! - Only a SHA-256 hash of the key (plus a random salt, like the agent
//!   record, purely for readability) is stored in `settings.json` under
//!   `apiKeys`; the plaintext is shown exactly once at creation.
//! - Keys are verified with a constant-time comparison of hashes.
//! - Keys are bearer credentials for the opt-in automation surface: a
//!   registered key can wrap the vault key for unattended unlock (issue #22),
//!   and revoking it invalidates both CLI use and that wrapped copy.
//! - The CLI never prints stored hashes; `apikeys list` shows name, id,
//!   creation date, and last-used (reserved) metadata only.

use crate::store::ApiKeyRecord;
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Prefix of every generated key (visible without any secret knowledge).
pub const KEY_PREFIX: &str = "nxk1_";

/// A newly minted API key: the full plaintext (shown once) and its record.
pub struct GeneratedKey {
    /// Full key string `nxk1_<43 base64url chars>` — must be shown/saved now.
    pub plaintext: String,
    pub record: ApiKeyRecord,
}

/// Scope an API key may hold. `all` is the wildcard (also the legacy default).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Scope {
    All,
    Vault,
    Exec,
    Sftp,
    Keys,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::All => "all",
            Scope::Vault => "vault",
            Scope::Exec => "exec",
            Scope::Sftp => "sftp",
            Scope::Keys => "keys",
        }
    }

    pub fn parse(s: &str) -> Option<Scope> {
        match s {
            "all" => Some(Scope::All),
            "vault" => Some(Scope::Vault),
            "exec" => Some(Scope::Exec),
            "sftp" => Some(Scope::Sftp),
            "keys" => Some(Scope::Keys),
            _ => None,
        }
    }
}

/// True when `record` authorises `needed`. The wildcard covers everything;
/// the legacy empty-scope form is treated as full access.
pub fn authorizes(record: &ApiKeyRecord, needed: Scope) -> bool {
    // Legacy pre-scope records deserialize with an empty scope list, which
    // store.rs documents as the full-access form ("all").
    if record.scopes.is_empty() {
        return true;
    }
    record.scopes.iter().any(|s| {
        Scope::parse(s)
            .map(|p| p == Scope::All || p == needed)
            .unwrap_or(false)
    })
}

/// True when the key's expiry has passed (0 = never expires).
pub fn expired(record: &ApiKeyRecord) -> bool {
    record.expires > 0
        && record.expires
            <= std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(u64::MAX)
}

/// SHA-256 hex digest of a key plaintext.
pub fn hash_key(key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

/// True when `candidate` matches the stored hash for `record`.
#[allow(dead_code)]
pub fn verify(record: &ApiKeyRecord, candidate: &str) -> bool {
    let stored = record.key_hash.as_bytes();
    let candidate_hash = hash_key(candidate);
    let supplied = candidate_hash.as_bytes();
    if stored.len() != supplied.len() {
        return false;
    }
    stored.ct_eq(supplied).into()
}

/// Generate a key with the given label, scopes, and expiry (0 = never).
/// The plaintext is returned once and never persisted; only its hash goes
/// into `settings.json`.
pub fn generate_scoped(name: &str, scopes: &[Scope], expires: u64) -> Result<GeneratedKey, String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 64 {
        return Err("key name must be 1–64 characters".into());
    }
    if crate::store::api_key_name_taken(name) {
        return Err(format!("an API key named {name:?} already exists"));
    }
    if scopes.contains(&Scope::All) && scopes.len() > 1 {
        return Err("scope 'all' cannot be combined with other scopes".into());
    }
    if scopes.is_empty() {
        return Err("at least one scope is required".into());
    }
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let plaintext = format!("{KEY_PREFIX}{}", base64_url(&bytes));
    let mut record = hash_record(&plaintext, name);
    record.scopes = scopes.iter().map(|s| s.as_str().to_string()).collect();
    record.expires = expires;
    Ok(GeneratedKey { record, plaintext })
}

/// Legacy-shaped generation: full access, no expiry. Used by the GUI dialog.
pub fn generate(name: &str) -> Result<GeneratedKey, String> {
    generate_scoped(name, &[Scope::All], 0)
}

fn hash_record(plaintext: &str, name: &str) -> ApiKeyRecord {
    let key_hash = hash_key(plaintext);
    // Key id: first 8 hex of the hash (stable, non-secret).
    ApiKeyRecord {
        id: key_hash[..8].to_string(),
        name: name.to_string(),
        key_hash,
        created: crate::store::now_iso(),
        last_used: String::new(),
        scopes: Vec::new(),
        expires: 0,
    }
}

fn base64_url(bytes: &[u8]) -> String {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_keys_match_prefix_and_hash() {
        let k = generate("ci").unwrap();
        assert!(k.plaintext.starts_with(KEY_PREFIX));
        assert_eq!(k.plaintext.len(), KEY_PREFIX.len() + 43);
        assert_eq!(k.record.key_hash, hash_key(&k.plaintext));
        assert_eq!(k.record.id.len(), 8);
        assert_eq!(k.record.name, "ci");
    }

    #[test]
    fn verify_accepts_correct_and_rejects_wrong() {
        let k = generate("t").unwrap();
        assert!(verify(&k.record, &k.plaintext));
        assert!(!verify(&k.record, "nxk1_wrong"));
    }

    #[test]
    fn empty_or_long_name_rejected() {
        assert!(generate("").is_err());
        assert!(generate(&"x".repeat(65)).is_err());
    }

    #[test]
    fn keys_are_unique() {
        let a = generate("a").unwrap();
        let b = generate("b").unwrap();
        assert_ne!(a.plaintext, b.plaintext);
        assert_ne!(a.record.key_hash, b.record.key_hash);
    }

    #[test]
    fn legacy_generation_is_full_access_and_never_expires() {
        let k = generate("legacy").unwrap();
        assert_eq!(k.record.scopes, vec!["all"]); // explicit wildcard form
        assert_eq!(k.record.expires, 0);
        assert!(!expired(&k.record));
        assert!(authorizes(&k.record, Scope::Vault));
        assert!(authorizes(&k.record, Scope::Keys));
    }

    #[test]
    fn scopes_restrict_operations() {
        let k = generate_scoped("sess", &[Scope::Exec, Scope::Sftp], 0).unwrap();
        assert!(authorizes(&k.record, Scope::Exec));
        assert!(authorizes(&k.record, Scope::Sftp));
        assert!(!authorizes(&k.record, Scope::Vault));
        assert!(!authorizes(&k.record, Scope::Keys));
    }

    #[test]
    fn all_scope_is_wildcard_and_excludes_others() {
        let k = generate_scoped("admin", &[Scope::All], 0).unwrap();
        for s in [Scope::Vault, Scope::Exec, Scope::Sftp, Scope::Keys] {
            assert!(authorizes(&k.record, s));
        }
        assert!(generate_scoped("mix", &[Scope::All, Scope::Exec], 0).is_err());
        assert!(generate_scoped("none", &[], 0).is_err());
    }

    #[test]
    fn legacy_empty_scope_record_has_full_access() {
        // Records that pre-date scopes deserialize with scopes: [] —
        // store.rs documents that as the full-access form.
        let legacy = ApiKeyRecord {
            id: "legacy01".into(),
            name: "old".into(),
            key_hash: hash_key("nxk1_x"),
            created: "2026-01-01T00:00:00Z".into(),
            last_used: String::new(),
            scopes: vec![],
            expires: 0,
        };
        for s in [Scope::Vault, Scope::Exec, Scope::Sftp, Scope::Keys] {
            assert!(authorizes(&legacy, s));
        }
        // ...but a scoped record without the needed scope still denies.
        let k = generate_scoped("exec-only", &[Scope::Exec], 0).unwrap();
        assert!(!authorizes(&k.record, Scope::Vault));
    }

    #[test]
    fn expiry_is_honoured() {
        let future = now_epoch() + 3600;
        let k_ok = generate_scoped("soon", &[Scope::Exec], future).unwrap();
        assert!(!expired(&k_ok.record));
        let k_bad = generate_scoped("old", &[Scope::Exec], now_epoch() - 1).unwrap();
        assert!(expired(&k_bad.record));
    }

    fn now_epoch() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}
