//! **DEMO / POC — NOT AUDITED, NOT A PRODUCTION ZK-SNARK.**
//!
//! Reference proof-of-concept for `akshar-zkp-v1`: binding a PDF document's SHA-256
//! digest (and optional `FormSchema` SHA-256) to an issuer's enrolled-signer Merkle
//! root (e.g. `secondfactor.ai`) using domain-separated SHA-256 commitments and
//! deterministic nullifiers — with zero new dependencies across native and `wasm32`.
//!
//! ## What this POC demonstrates
//! - **Document binding (anti-replay):** any 1-byte PDF edit fails verification.
//! - **Schema binding:** optional `form_schema_sha256` binds to a specific form layout.
//! - **Issuer set membership:** Merkle path verifies inclusion under `issuer_merkle_root`.
//! - **Nullifier:** `SHA-256("akshar-zkp-v1:nullifier" || secret || doc_sha256)` detects
//!   duplicate submissions on the same PDF while staying unlinkable across different PDFs.
//!
//! ## What this POC does NOT provide yet
//! - True zero-knowledge indistinguishability of Merkle sibling hashes (production
//!   should replace the Merkle commitment backend with a real Noir/Halo2/BBS+ circuit
//!   and an accredited issuer trust root — e.g. Nagarik App / PAdES CA).
//! - Legal equivalence to a wet-ink Nepali thumbprint (**औंठाको छाप**).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const ZKP_POC_SCHEMA: &str = "akshar-zkp-v1";
const LEAF_DOMAIN: &[u8] = b"akshar-zkp-v1:leaf\0";
const NODE_DOMAIN: &[u8] = b"akshar-zkp-v1:node\0";
const NULLIFIER_DOMAIN: &[u8] = b"akshar-zkp-v1:nullifier\0";
const COMMITMENT_DOMAIN: &[u8] = b"akshar-zkp-v1:commit\0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MerkleSibling {
    /// Lowercase 64-char hex SHA-256 digest of the sibling node.
    pub hash: String,
    /// `true` if this sibling sits on the left (`H(sibling || current)`).
    pub is_left: bool,
}

/// Self-contained, PDF-embeddable `akshar-zkp-v1` proof bundle (DEMO / POC only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZkpIdentityBundle {
    pub schema: String,
    /// Always explicitly marked `false` for this hash-based POC.
    pub audited: bool,
    pub issuer: String,
    pub issuer_merkle_root: String,
    pub doc_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form_schema_sha256: Option<String>,
    pub issued_at: String,
    /// Domain-separated deterministic nullifier (`H(secret, doc_sha256)`).
    pub nullifier: String,
    /// Commitment binding the leaf hash, nullifier, `doc_sha256`, and optional schema hash.
    pub binding_commitment: String,
    /// Leaf commitment (`H(secret)`) — never the raw `secret`.
    pub leaf_commitment: String,
    pub merkle_path: Vec<MerkleSibling>,
}

impl ZkpIdentityBundle {
    /// Compact human-visible stamp string for a `Thumbprint` / `Signature` box.
    pub fn display_stamp(&self) -> String {
        let short = &self.nullifier[..self.nullifier.len().min(10)];
        format!("ZKP DEMO · {short} · {} (NOT AUDITED)", self.issuer)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifierPolicy<'a> {
    pub expected_issuer: &'a str,
    pub trusted_merkle_root: &'a str,
    pub expected_doc_sha256: &'a str,
    pub expected_form_schema_sha256: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ZkpError {
    #[error("Unsupported ZKP schema '{0}' (expected '{ZKP_POC_SCHEMA}')")]
    UnsupportedSchema(String),
    #[error("Issuer mismatch: expected '{expected}', got '{actual}'")]
    IssuerMismatch { expected: String, actual: String },
    #[error("Document SHA-256 mismatch (proof is not bound to this PDF)")]
    DocumentHashMismatch,
    #[error("Form schema SHA-256 mismatch")]
    SchemaHashMismatch,
    #[error("Invalid hex digest in '{0}'")]
    InvalidDigest(&'static str),
    #[error("Merkle path does not resolve to trusted issuer root")]
    MerkleRootMismatch,
    #[error("Binding commitment verification failed")]
    CommitmentMismatch,
}

fn hash_leaf(user_secret: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(LEAF_DOMAIN);
    h.update(user_secret);
    h.finalize().into()
}

fn hash_node(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(NODE_DOMAIN);
    h.update(left);
    h.update(right);
    h.finalize().into()
}

fn hash_nullifier(user_secret: &[u8], doc_sha256_lower: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(NULLIFIER_DOMAIN);
    h.update(user_secret);
    h.update(b":");
    h.update(doc_sha256_lower.as_bytes());
    h.finalize().into()
}

fn hash_binding(
    leaf: &[u8; 32],
    nullifier: &[u8; 32],
    doc_sha256_lower: &str,
    form_schema_sha256_lower: Option<&str>,
    issuer: &str,
    issued_at: &str,
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(COMMITMENT_DOMAIN);
    h.update(leaf);
    h.update(nullifier);
    h.update(doc_sha256_lower.as_bytes());
    h.update(b"\0");
    if let Some(s) = form_schema_sha256_lower {
        h.update(s.as_bytes());
    }
    h.update(b"\0");
    h.update(issuer.as_bytes());
    h.update(b"\0");
    h.update(issued_at.as_bytes());
    h.finalize().into()
}

fn parse_digest32(raw: &str, field: &'static str) -> Result<[u8; 32], ZkpError> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ZkpError::InvalidDigest(field));
    }
    let bytes = hex::decode(trimmed).map_err(|_| ZkpError::InvalidDigest(field))?;
    bytes
        .try_into()
        .map_err(|_| ZkpError::InvalidDigest(field))
}

/// Build an issuer Merkle tree over enrolled user secrets (for POC/testing)
/// and return `(merkle_root_hex, merkle_path_for_index)`.
pub fn build_merkle_tree_proof(
    enrolled_secrets: &[&[u8]],
    target_index: usize,
) -> Option<(String, Vec<MerkleSibling>)> {
    if enrolled_secrets.is_empty() || target_index >= enrolled_secrets.len() {
        return None;
    }
    let mut level: Vec<[u8; 32]> = enrolled_secrets.iter().map(|s| hash_leaf(s)).collect();
    let mut idx = target_index;
    let mut path = Vec::new();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        for i in (0..level.len()).step_by(2) {
            let left = level[i];
            let right = if i + 1 < level.len() {
                level[i + 1]
            } else {
                left
            };
            if i == idx || i + 1 == idx {
                if idx == i {
                    path.push(MerkleSibling {
                        hash: hex::encode(right),
                        is_left: false,
                    });
                } else {
                    path.push(MerkleSibling {
                        hash: hex::encode(left),
                        is_left: true,
                    });
                }
            }
            next.push(hash_node(&left, &right));
        }
        idx /= 2;
        level = next;
    }
    Some((hex::encode(level[0]), path))
}

/// Generate a `akshar-zkp-v1` POC bundle bound to `doc_sha256` (and optional schema hash).
pub fn prove_identity_poc(
    issuer: &str,
    user_secret: &[u8],
    merkle_root_hex: &str,
    merkle_path: Vec<MerkleSibling>,
    doc_sha256: &str,
    form_schema_sha256: Option<&str>,
    issued_at: &str,
) -> ZkpIdentityBundle {
    let doc_lower = doc_sha256.trim().to_ascii_lowercase();
    let schema_lower = form_schema_sha256.map(|s| s.trim().to_ascii_lowercase());
    let leaf = hash_leaf(user_secret);
    let nullifier = hash_nullifier(user_secret, &doc_lower);
    let binding = hash_binding(
        &leaf,
        &nullifier,
        &doc_lower,
        schema_lower.as_deref(),
        issuer,
        issued_at,
    );
    ZkpIdentityBundle {
        schema: ZKP_POC_SCHEMA.to_owned(),
        audited: false,
        issuer: issuer.to_owned(),
        issuer_merkle_root: merkle_root_hex.trim().to_ascii_lowercase(),
        doc_sha256: doc_lower,
        form_schema_sha256: schema_lower,
        issued_at: issued_at.to_owned(),
        nullifier: hex::encode(nullifier),
        binding_commitment: hex::encode(binding),
        leaf_commitment: hex::encode(leaf),
        merkle_path,
    }
}

/// Verify an `akshar-zkp-v1` proof bundle against a verifier policy.
pub fn verify_identity_poc(
    bundle: &ZkpIdentityBundle,
    policy: &VerifierPolicy<'_>,
) -> Result<(), ZkpError> {
    if bundle.schema != ZKP_POC_SCHEMA {
        return Err(ZkpError::UnsupportedSchema(bundle.schema.clone()));
    }
    if bundle.issuer != policy.expected_issuer {
        return Err(ZkpError::IssuerMismatch {
            expected: policy.expected_issuer.to_owned(),
            actual: bundle.issuer.clone(),
        });
    }
    let expected_doc = policy.expected_doc_sha256.trim().to_ascii_lowercase();
    if bundle.doc_sha256.trim().to_ascii_lowercase() != expected_doc {
        return Err(ZkpError::DocumentHashMismatch);
    }
    let expected_schema = policy
        .expected_form_schema_sha256
        .map(|s| s.trim().to_ascii_lowercase());
    let actual_schema = bundle
        .form_schema_sha256
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase());
    if expected_schema != actual_schema {
        return Err(ZkpError::SchemaHashMismatch);
    }

    let trusted_root = parse_digest32(policy.trusted_merkle_root, "trusted_merkle_root")?;
    let declared_root = parse_digest32(&bundle.issuer_merkle_root, "issuer_merkle_root")?;
    if trusted_root != declared_root {
        return Err(ZkpError::MerkleRootMismatch);
    }

    let leaf = parse_digest32(&bundle.leaf_commitment, "leaf_commitment")?;
    let nullifier = parse_digest32(&bundle.nullifier, "nullifier")?;
    let expected_binding = hash_binding(
        &leaf,
        &nullifier,
        &expected_doc,
        actual_schema.as_deref(),
        &bundle.issuer,
        &bundle.issued_at,
    );
    let actual_binding = parse_digest32(&bundle.binding_commitment, "binding_commitment")?;
    if expected_binding != actual_binding {
        return Err(ZkpError::CommitmentMismatch);
    }

    let mut cur = leaf;
    for sib in &bundle.merkle_path {
        let sib_bytes = parse_digest32(&sib.hash, "merkle_path.hash")?;
        cur = if sib.is_left {
            hash_node(&sib_bytes, &cur)
        } else {
            hash_node(&cur, &sib_bytes)
        };
    }
    if cur != trusted_root {
        return Err(ZkpError::MerkleRootMismatch);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_sha256_hex;

    fn sample_setup() -> (String, Vec<MerkleSibling>, String, String) {
        let secrets: [&[u8]; 3] = [b"synthetic-user-a", b"synthetic-user-b", b"synthetic-user-c"];
        let (root, path) = build_merkle_tree_proof(&secrets, 1).unwrap();
        let doc_sha = pdf_sha256_hex(b"%PDF-1.4 synthetic doc");
        let schema_sha = pdf_sha256_hex(b"synthetic-schema-v1");
        (root, path, doc_sha, schema_sha)
    }

    #[test]
    fn valid_proof_verifies_and_never_leaks_secret() {
        let (root, path, doc_sha, schema_sha) = sample_setup();
        let bundle = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path,
            &doc_sha,
            Some(&schema_sha),
            "2026-12-27T17:00:00Z",
        );
        assert!(!bundle.audited);
        let json = serde_json::to_string(&bundle).unwrap();
        assert!(!json.contains("synthetic-user-b"));
        assert!(bundle.display_stamp().contains("NOT AUDITED"));
        verify_identity_poc(
            &bundle,
            &VerifierPolicy {
                expected_issuer: "secondfactor.ai",
                trusted_merkle_root: &root,
                expected_doc_sha256: &doc_sha,
                expected_form_schema_sha256: Some(&schema_sha),
            },
        )
        .unwrap();
    }

    #[test]
    fn single_byte_pdf_change_rejects_proof() {
        let (root, path, doc_sha, schema_sha) = sample_setup();
        let bundle = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path,
            &doc_sha,
            Some(&schema_sha),
            "2026-12-27T17:00:00Z",
        );
        let tampered_sha = pdf_sha256_hex(b"%PDF-1.4 synthetic dod");
        let err = verify_identity_poc(
            &bundle,
            &VerifierPolicy {
                expected_issuer: "secondfactor.ai",
                trusted_merkle_root: &root,
                expected_doc_sha256: &tampered_sha,
                expected_form_schema_sha256: Some(&schema_sha),
            },
        )
        .unwrap_err();
        assert_eq!(err, ZkpError::DocumentHashMismatch);
    }

    #[test]
    fn schema_hash_mismatch_and_tampered_merkle_path_fail() {
        let (root, mut path, doc_sha, schema_sha) = sample_setup();
        let bundle = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path.clone(),
            &doc_sha,
            Some(&schema_sha),
            "2026-12-27T17:00:00Z",
        );
        let other_schema = pdf_sha256_hex(b"other-schema");
        assert_eq!(
            verify_identity_poc(
                &bundle,
                &VerifierPolicy {
                    expected_issuer: "secondfactor.ai",
                    trusted_merkle_root: &root,
                    expected_doc_sha256: &doc_sha,
                    expected_form_schema_sha256: Some(&other_schema),
                },
            )
            .unwrap_err(),
            ZkpError::SchemaHashMismatch
        );

        path[0].hash = "0".repeat(64);
        let bad_path_bundle = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path,
            &doc_sha,
            Some(&schema_sha),
            "2026-12-27T17:00:00Z",
        );
        assert_eq!(
            verify_identity_poc(
                &bad_path_bundle,
                &VerifierPolicy {
                    expected_issuer: "secondfactor.ai",
                    trusted_merkle_root: &root,
                    expected_doc_sha256: &doc_sha,
                    expected_form_schema_sha256: Some(&schema_sha),
                },
            )
            .unwrap_err(),
            ZkpError::MerkleRootMismatch
        );
    }

    #[test]
    fn nullifier_is_deterministic_per_doc_and_unlinkable_across_docs() {
        let (root, path, doc_a, schema_sha) = sample_setup();
        let doc_b = pdf_sha256_hex(b"%PDF-1.4 different doc");
        let b1 = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path.clone(),
            &doc_a,
            Some(&schema_sha),
            "2026-12-27T17:00:00Z",
        );
        let b2 = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path.clone(),
            &doc_a,
            Some(&schema_sha),
            "2026-12-27T17:05:00Z",
        );
        let b3 = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path,
            &doc_b,
            Some(&schema_sha),
            "2026-12-27T17:00:00Z",
        );
        assert_eq!(b1.nullifier, b2.nullifier);
        assert_ne!(b1.nullifier, b3.nullifier);
    }
}
