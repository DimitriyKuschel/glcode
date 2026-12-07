use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Errors returned during plugin registry parsing or package integrity checks.
#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("failed to parse registry index JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid expected SHA-256 hex digest: {0}")]
    InvalidDigestHex(String),
    #[error("SHA-256 checksum mismatch: expected {expected}, computed {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("invalid registry entry '{id}': {reason}")]
    InvalidEntry { id: String, reason: String },
}

/// Entry describing a single published plugin release in the open registry index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryPluginEntry {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub version: Version,
    #[serde(default = "crate::versioning::current_api_version")]
    pub api_version: Version,
    pub download_url: String,
    pub sha256: String,
    pub signature_ed25519_hex: String,
    /// What the index *claims*. It proves nothing on its own: a package counts as verified
    /// only after [`RegistryPluginEntry::verify_signature`] succeeds with a trusted key.
    pub verified: bool,
}

impl RegistryPluginEntry {
    /// Validate basic security invariants of a registry entry.
    pub fn validate(&self) -> Result<(), RegistryError> {
        if self.id.trim().is_empty() {
            return Err(RegistryError::InvalidEntry {
                id: self.id.clone(),
                reason: "plugin id must not be empty".to_string(),
            });
        }
        if !self.download_url.starts_with("https://") {
            return Err(RegistryError::InvalidEntry {
                id: self.id.clone(),
                reason: "download_url must use HTTPS".to_string(),
            });
        }
        let sha_bytes =
            hex::decode(self.sha256.trim()).map_err(|_| RegistryError::InvalidEntry {
                id: self.id.clone(),
                reason: "sha256 is not valid hex".to_string(),
            })?;
        if sha_bytes.len() != 32 {
            return Err(RegistryError::InvalidEntry {
                id: self.id.clone(),
                reason: format!("sha256 must be 32 bytes, got {}", sha_bytes.len()),
            });
        }
        if self.verified {
            self.signature_bytes()?;
        }
        Ok(())
    }

    /// The message a publisher signs: `"<id>@<version>:<sha256 hex, lower case>"`.
    pub fn signed_message(&self) -> String {
        format!(
            "{}@{}:{}",
            self.id,
            self.version,
            self.sha256.trim().to_ascii_lowercase()
        )
    }

    fn signature_bytes(&self) -> Result<[u8; 64], RegistryError> {
        let invalid = |reason: String| RegistryError::InvalidEntry {
            id: self.id.clone(),
            reason,
        };
        let raw = hex::decode(self.signature_ed25519_hex.trim())
            .map_err(|_| invalid("signature_ed25519_hex is not valid hex".to_string()))?;
        raw.try_into().map_err(|v: Vec<u8>| {
            invalid(format!(
                "Ed25519 signature must be 64 bytes, got {}",
                v.len()
            ))
        })
    }

    /// Verifies the entry's Ed25519 signature over [`Self::signed_message`] with the
    /// publisher's 32-byte public key. This — not the `verified` flag — is what makes a
    /// package trusted.
    pub fn verify_signature(&self, publisher_public_key: &[u8; 32]) -> Result<(), RegistryError> {
        use ed25519_dalek::{Signature, Verifier, VerifyingKey};
        let invalid = |reason: &str| RegistryError::InvalidEntry {
            id: self.id.clone(),
            reason: reason.to_string(),
        };
        let key = VerifyingKey::from_bytes(publisher_public_key)
            .map_err(|_| invalid("publisher public key is not a valid Ed25519 key"))?;
        let sig = Signature::from_bytes(&self.signature_bytes()?);
        key.verify(self.signed_message().as_bytes(), &sig)
            .map_err(|_| invalid("Ed25519 signature does not match the publisher key"))
    }
}

/// Open git-hosted registry index of GLCode plugins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryIndex {
    pub schema_version: u32,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub plugins: Vec<RegistryPluginEntry>,
}

impl RegistryIndex {
    pub fn from_json_str(src: &str) -> Result<Self, RegistryError> {
        Ok(serde_json::from_str(src)?)
    }

    pub fn to_json_string(&self) -> Result<String, RegistryError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Return the latest version entry for `id`, if present.
    pub fn latest_for(&self, id: &str) -> Option<&RegistryPluginEntry> {
        self.plugins
            .iter()
            .filter(|entry| entry.id == id)
            .max_by(|a, b| a.version.cmp(&b.version))
    }

    /// Find an exact `(id, version)` entry.
    pub fn find_version(&self, id: &str, version: &Version) -> Option<&RegistryPluginEntry> {
        self.plugins
            .iter()
            .find(|entry| entry.id == id && &entry.version == version)
    }
}

/// Compute lowercase hex-encoded SHA-256 digest of `bytes`.
pub fn compute_sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Verify that `bytes` matches `expected_hex` (case-insensitive SHA-256 hex digest).
pub fn verify_package_sha256(bytes: &[u8], expected_hex: &str) -> Result<(), RegistryError> {
    let trimmed = expected_hex.trim();
    let expected_bytes = hex::decode(trimmed)
        .map_err(|e| RegistryError::InvalidDigestHex(format!("{trimmed}: {e}")))?;
    if expected_bytes.len() != 32 {
        return Err(RegistryError::InvalidDigestHex(format!(
            "expected 64 hex chars (32 bytes), got {} bytes",
            expected_bytes.len()
        )));
    }

    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let actual_bytes = hasher.finalize();

    // Constant-time comparison to avoid timing side channels.
    let mut diff: u8 = 0;
    for (a, b) in actual_bytes.iter().zip(expected_bytes.iter()) {
        diff |= a ^ b;
    }

    if diff == 0 {
        Ok(())
    } else {
        Err(RegistryError::ChecksumMismatch {
            expected: trimmed.to_ascii_lowercase(),
            actual: hex::encode(actual_bytes),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_verification_accepts_valid_and_rejects_tampered() {
        let payload = b"glcode-plugin-package-bytes";
        let digest = compute_sha256_hex(payload);

        assert!(verify_package_sha256(payload, &digest).is_ok());
        assert!(verify_package_sha256(payload, &digest.to_ascii_uppercase()).is_ok());

        let tampered = verify_package_sha256(b"tampered-bytes", &digest);
        assert!(matches!(
            tampered,
            Err(RegistryError::ChecksumMismatch { .. })
        ));

        let malformed = verify_package_sha256(payload, "not-hex");
        assert!(matches!(malformed, Err(RegistryError::InvalidDigestHex(_))));

        let short = verify_package_sha256(payload, "deadbeef");
        assert!(matches!(short, Err(RegistryError::InvalidDigestHex(_))));
    }

    #[test]
    fn registry_index_roundtrip_and_entry_validation() {
        let entry = RegistryPluginEntry {
            id: "community.graphql".to_string(),
            name: "GraphQL Support".to_string(),
            version: Version::new(1, 0, 0),
            api_version: Version::new(0, 1, 0),
            download_url: "https://registry.glcode.dev/packages/graphql-1.0.0.tar.gz".to_string(),
            sha256: compute_sha256_hex(b"pkg"),
            signature_ed25519_hex: "aa".repeat(64),
            verified: true,
        };
        entry.validate().expect("valid entry");

        let index = RegistryIndex {
            schema_version: 1,
            updated_at: "2026-12-01T00:00:00Z".to_string(),
            plugins: vec![entry.clone()],
        };
        let json = index.to_json_string().expect("serialize");
        let parsed = RegistryIndex::from_json_str(&json).expect("deserialize");
        assert_eq!(parsed, index);
        assert_eq!(parsed.latest_for("community.graphql"), Some(&entry));

        let mut http_entry = entry;
        http_entry.download_url = "http://insecure.example/pkg.tar.gz".to_string();
        assert!(http_entry.validate().is_err());
    }
}

#[cfg(test)]
mod signature_tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn verifies_real_signatures_and_rejects_forgeries() {
        let signing = SigningKey::from_bytes(&[7u8; 32]);
        let mut entry = RegistryPluginEntry {
            id: "acme.tool".into(),
            name: "Tool".into(),
            version: Version::new(1, 2, 3),
            api_version: crate::versioning::current_api_version(),
            download_url: "https://example.com/tool.zip".into(),
            sha256: "ab".repeat(32),
            signature_ed25519_hex: String::new(),
            verified: true,
        };
        let sig = signing.sign(entry.signed_message().as_bytes());
        entry.signature_ed25519_hex = hex::encode(sig.to_bytes());
        let public = signing.verifying_key().to_bytes();
        assert!(entry.verify_signature(&public).is_ok());

        // Any 64 bytes used to pass the old length-only check; they must not verify.
        let mut forged = entry.clone();
        forged.signature_ed25519_hex = "00".repeat(64);
        assert!(forged.validate().is_ok());
        assert!(forged.verify_signature(&public).is_err());

        // A swapped package hash invalidates the signature.
        let mut swapped = entry.clone();
        swapped.sha256 = "cd".repeat(32);
        assert!(swapped.verify_signature(&public).is_err());
    }
}
