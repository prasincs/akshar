//! **DEMO / POC — NOT AUDITED, NOT ZERO-KNOWLEDGE, NOT FOR PRODUCTION TRUST.**
//!
//! Reference structural harness for `akshar-zkp-v1`: binding a PDF document's SHA-256
//! digest (and optional `FormSchema` SHA-256) to a fixed-depth Merkle tree commitment
//! using canonical lowercase hex digests and length-prefixed SHA-256 framing — with
//! zero new dependencies across native and `wasm32`.
//!
//! ## Critical limitations (flagged by 3 independent audits: Carbon, Neon, Claude CLI)
//! 1. **Not unforgeable without a signature or ZK circuit:** `binding_commitment` hashes
//!    public fields only — it does **not** prove knowledge of `user_secret`. A real
//!    deployment MUST use either an asymmetric issuer signature (e.g. Ed25519 / SD-JWT +
//!    WebAuthn) or a real pure-Rust ZK circuit (BBS+ over BLS12-381 or Halo2/IPA).
//! 2. **Not unlinkable:** `leaf_commitment` and `merkle_path` are published in cleartext,
//!    so proofs from the same leaf are linkable across documents.
//! 3. **No circular whole-file embedding:** keep bundles as detached sidecars (`*.akshar-zkp.json`)
//!    until ISO 32000-2 / PAdES `/ByteRange` incremental updates are implemented.
//! 4. **Not legally equivalent** to a wet-ink Nepali thumbprint (**औंठाको छाप**).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const ZKP_POC_SCHEMA: &str = "akshar-zkp-v1";
pub const MAX_MERKLE_DEPTH: usize = 64;
const LEAF_DOMAIN: &[u8] = b"akshar-zkp-v1:leaf\0";
const NODE_DOMAIN: &[u8] = b"akshar-zkp-v1:node\0";
const NULLIFIER_DOMAIN: &[u8] = b"akshar-zkp-v1:nullifier\0";
const COMMITMENT_DOMAIN: &[u8] = b"akshar-zkp-v1:commit\0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MerkleSibling {
    /// Canonical lowercase 64-char hex SHA-256 digest of the sibling node.
    pub hash: String,
    /// `true` if this sibling sits on the left (`H(sibling || current)`).
    pub is_left: bool,
}

/// Self-contained `akshar-zkp-v1` proof bundle (DEMO / POC only — detached sidecar).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZkpIdentityBundle {
    pub schema: String,
    /// Must always be `false` for this hash-only POC; `verify_identity_poc` rejects `true`.
    pub audited: bool,
    pub issuer: String,
    pub issuer_merkle_root: String,
    pub doc_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form_schema_sha256: Option<String>,
    pub issued_at: String,
    /// Domain-separated deterministic nullifier (`H(secret, doc_sha256)`).
    pub nullifier: String,
    /// Length-prefixed commitment binding schema, audited flag, leaf, nullifier, doc & schema hashes.
    pub binding_commitment: String,
    /// Leaf commitment (`H(secret)`) — LINKABLE across documents in this non-SNARK POC.
    pub leaf_commitment: String,
    pub merkle_path: Vec<MerkleSibling>,
}

impl ZkpIdentityBundle {
    /// UTF-8-safe human-visible stamp label (strips control/BiDi characters from `issuer`).
    pub fn display_stamp(&self) -> String {
        let short: String = self.nullifier.chars().take(10).collect();
        let safe_issuer: String = self
            .issuer
            .chars()
            .filter(|c| !c.is_control() && !matches!(*c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
            .take(64)
            .collect();
        format!("POC DEMO · {short} · {safe_issuer} (NOT AUDITED / NOT ZKP)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifierPolicy<'a> {
    pub expected_issuer: &'a str,
    pub trusted_merkle_root: &'a str,
    /// Enforces exact Merkle tree depth, blocking empty-path and interior-node truncation forgeries.
    pub expected_tree_depth: usize,
    pub expected_doc_sha256: &'a str,
    pub expected_form_schema_sha256: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ZkpError {
    #[error("Unsupported ZKP schema '{0}' (expected '{ZKP_POC_SCHEMA}')")]
    UnsupportedSchema(String),
    #[error("POC bundle must have audited=false")]
    InvalidAuditedClaim,
    #[error("Issuer mismatch")]
    IssuerMismatch,
    #[error("Document SHA-256 mismatch (proof is not bound to this PDF)")]
    DocumentHashMismatch,
    #[error("Form schema SHA-256 mismatch")]
    SchemaHashMismatch,
    #[error("Invalid canonical lowercase SHA-256 hex digest in '{0}'")]
    InvalidDigest(&'static str),
    #[error("Merkle path depth {actual} does not match required depth {expected}")]
    InvalidMerkleDepth { expected: usize, actual: usize },
    #[error("Merkle path depth {0} exceeds maximum {MAX_MERKLE_DEPTH}")]
    MerkleDepthExceeded(usize),
    #[error("Merkle path does not resolve to trusted issuer root")]
    MerkleRootMismatch,
    #[error("Binding commitment verification failed")]
    CommitmentMismatch,
}

fn update_len_prefixed(h: &mut Sha256, bytes: &[u8]) {
    h.update((bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

fn hash_leaf(user_secret: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(LEAF_DOMAIN);
    update_len_prefixed(&mut h, user_secret);
    h.finalize().into()
}

fn hash_node(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(NODE_DOMAIN);
    h.update(left);
    h.update(right);
    h.finalize().into()
}

fn hash_nullifier(user_secret: &[u8], doc_digest: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(NULLIFIER_DOMAIN);
    update_len_prefixed(&mut h, user_secret);
    h.update(doc_digest);
    h.finalize().into()
}

#[allow(clippy::too_many_arguments)]
fn hash_binding(
    schema: &str,
    audited: bool,
    leaf: &[u8; 32],
    nullifier: &[u8; 32],
    doc_digest: &[u8; 32],
    form_schema_digest: Option<&[u8; 32]>,
    issuer: &str,
    issued_at: &str,
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(COMMITMENT_DOMAIN);
    update_len_prefixed(&mut h, schema.as_bytes());
    h.update([u8::from(audited)]);
    h.update(leaf);
    h.update(nullifier);
    h.update(doc_digest);
    match form_schema_digest {
        Some(d) => {
            h.update([1u8]);
            h.update(d);
        }
        None => {
            h.update([0u8]);
        }
    }
    update_len_prefixed(&mut h, issuer.as_bytes());
    update_len_prefixed(&mut h, issued_at.as_bytes());
    h.finalize().into()
}

fn parse_canonical_digest32(raw: &str, field: &'static str) -> Result<[u8; 32], ZkpError> {
    if raw.len() != 64
        || !raw
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(ZkpError::InvalidDigest(field));
    }
    let bytes = hex::decode(raw).map_err(|_| ZkpError::InvalidDigest(field))?;
    bytes
        .try_into()
        .map_err(|_| ZkpError::InvalidDigest(field))
}

/// Build an issuer Merkle tree over enrolled **leaf commitments** (never raw user secrets
/// in production!) padded to a power-of-two depth using a domain-separated empty leaf sentinel.
pub fn build_merkle_tree_proof(
    enrolled_secrets: &[&[u8]],
    target_index: usize,
) -> Option<(String, Vec<MerkleSibling>)> {
    if enrolled_secrets.is_empty() || target_index >= enrolled_secrets.len() {
        return None;
    }
    let empty_leaf: [u8; 32] = {
        let mut h = Sha256::new();
        h.update(b"akshar-zkp-v1:empty-leaf\0");
        h.finalize().into()
    };
    let padded_len = enrolled_secrets.len().next_power_of_two().max(2);
    let mut level: Vec<[u8; 32]> = enrolled_secrets.iter().map(|s| hash_leaf(s)).collect();
    level.resize(padded_len, empty_leaf);

    let mut idx = target_index;
    let mut path = Vec::new();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len() / 2);
        for i in (0..level.len()).step_by(2) {
            let left = level[i];
            let right = level[i + 1];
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
) -> Result<ZkpIdentityBundle, ZkpError> {
    if merkle_path.len() > MAX_MERKLE_DEPTH {
        return Err(ZkpError::MerkleDepthExceeded(merkle_path.len()));
    }
    let root_norm = merkle_root_hex.to_ascii_lowercase();
    let _ = parse_canonical_digest32(&root_norm, "issuer_merkle_root")?;
    let doc_norm = doc_sha256.to_ascii_lowercase();
    let doc_digest = parse_canonical_digest32(&doc_norm, "doc_sha256")?;
    let schema_norm = form_schema_sha256.map(str::to_ascii_lowercase);
    let schema_digest = match schema_norm.as_deref() {
        Some(s) => Some(parse_canonical_digest32(s, "form_schema_sha256")?),
        None => None,
    };

    let leaf = hash_leaf(user_secret);
    let nullifier = hash_nullifier(user_secret, &doc_digest);
    let binding = hash_binding(
        ZKP_POC_SCHEMA,
        false,
        &leaf,
        &nullifier,
        &doc_digest,
        schema_digest.as_ref(),
        issuer,
        issued_at,
    );
    Ok(ZkpIdentityBundle {
        schema: ZKP_POC_SCHEMA.to_owned(),
        audited: false,
        issuer: issuer.to_owned(),
        issuer_merkle_root: root_norm,
        doc_sha256: doc_norm,
        form_schema_sha256: schema_norm,
        issued_at: issued_at.to_owned(),
        nullifier: hex::encode(nullifier),
        binding_commitment: hex::encode(binding),
        leaf_commitment: hex::encode(leaf),
        merkle_path,
    })
}

/// Verify an `akshar-zkp-v1` POC bundle against a strict `VerifierPolicy`.
/// Note: still DEMO-ONLY until backed by an issuer signature or ZK circuit.
pub fn verify_identity_poc(
    bundle: &ZkpIdentityBundle,
    policy: &VerifierPolicy<'_>,
) -> Result<(), ZkpError> {
    if bundle.schema != ZKP_POC_SCHEMA {
        return Err(ZkpError::UnsupportedSchema(bundle.schema.clone()));
    }
    if bundle.audited {
        return Err(ZkpError::InvalidAuditedClaim);
    }
    if bundle.merkle_path.len() > MAX_MERKLE_DEPTH {
        return Err(ZkpError::MerkleDepthExceeded(bundle.merkle_path.len()));
    }
    if bundle.merkle_path.len() != policy.expected_tree_depth {
        return Err(ZkpError::InvalidMerkleDepth {
            expected: policy.expected_tree_depth,
            actual: bundle.merkle_path.len(),
        });
    }
    if bundle.issuer != policy.expected_issuer {
        return Err(ZkpError::IssuerMismatch);
    }

    let expected_doc = parse_canonical_digest32(policy.expected_doc_sha256, "expected_doc_sha256")?;
    let actual_doc = parse_canonical_digest32(&bundle.doc_sha256, "doc_sha256")?;
    if expected_doc != actual_doc {
        return Err(ZkpError::DocumentHashMismatch);
    }

    let expected_schema = match policy.expected_form_schema_sha256 {
        Some(s) => Some(parse_canonical_digest32(s, "expected_form_schema_sha256")?),
        None => None,
    };
    let actual_schema = match bundle.form_schema_sha256.as_deref() {
        Some(s) => Some(parse_canonical_digest32(s, "form_schema_sha256")?),
        None => None,
    };
    if expected_schema != actual_schema {
        return Err(ZkpError::SchemaHashMismatch);
    }

    let trusted_root = parse_canonical_digest32(policy.trusted_merkle_root, "trusted_merkle_root")?;
    let declared_root = parse_canonical_digest32(&bundle.issuer_merkle_root, "issuer_merkle_root")?;
    if trusted_root != declared_root {
        return Err(ZkpError::MerkleRootMismatch);
    }

    let leaf = parse_canonical_digest32(&bundle.leaf_commitment, "leaf_commitment")?;
    let nullifier = parse_canonical_digest32(&bundle.nullifier, "nullifier")?;
    let expected_binding = hash_binding(
        &bundle.schema,
        bundle.audited,
        &leaf,
        &nullifier,
        &expected_doc,
        actual_schema.as_ref(),
        &bundle.issuer,
        &bundle.issued_at,
    );
    let actual_binding = parse_canonical_digest32(&bundle.binding_commitment, "binding_commitment")?;
    if expected_binding != actual_binding {
        return Err(ZkpError::CommitmentMismatch);
    }

    let mut cur = leaf;
    for sib in &bundle.merkle_path {
        let sib_bytes = parse_canonical_digest32(&sib.hash, "merkle_path.hash")?;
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
        let depth = path.len();
        let bundle = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path,
            &doc_sha,
            Some(&schema_sha),
            "2026-12-27T17:00:00Z",
        )
        .unwrap();
        assert!(!bundle.audited);
        let json = serde_json::to_string(&bundle).unwrap();
        assert!(!json.contains("synthetic-user-b"));
        assert!(bundle.display_stamp().contains("NOT AUDITED"));
        verify_identity_poc(
            &bundle,
            &VerifierPolicy {
                expected_issuer: "secondfactor.ai",
                trusted_merkle_root: &root,
                expected_tree_depth: depth,
                expected_doc_sha256: &doc_sha,
                expected_form_schema_sha256: Some(&schema_sha),
            },
        )
        .unwrap();
    }

    #[test]
    fn rejects_empty_path_forgery_and_audited_true() {
        let (root, path, doc_sha, schema_sha) = sample_setup();
        let depth = path.len();
        let mut forged = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path,
            &doc_sha,
            Some(&schema_sha),
            "2026-12-27T17:00:00Z",
        )
        .unwrap();

        // Attempt empty-path forgery using root as leaf.
        forged.leaf_commitment = root.clone();
        forged.merkle_path.clear();
        assert!(matches!(
            verify_identity_poc(
                &forged,
                &VerifierPolicy {
                    expected_issuer: "secondfactor.ai",
                    trusted_merkle_root: &root,
                    expected_tree_depth: depth,
                    expected_doc_sha256: &doc_sha,
                    expected_form_schema_sha256: Some(&schema_sha),
                },
            ),
            Err(ZkpError::InvalidMerkleDepth { .. })
        ));

        // Attempt flipping audited = true.
        forged.audited = true;
        assert_eq!(
            verify_identity_poc(
                &forged,
                &VerifierPolicy {
                    expected_issuer: "secondfactor.ai",
                    trusted_merkle_root: &root,
                    expected_tree_depth: depth,
                    expected_doc_sha256: &doc_sha,
                    expected_form_schema_sha256: Some(&schema_sha),
                },
            )
            .unwrap_err(),
            ZkpError::InvalidAuditedClaim
        );
    }

    #[test]
    fn rejects_uppercase_or_whitespace_digest_malleability_and_safe_stamp() {
        let (root, path, doc_sha, schema_sha) = sample_setup();
        let depth = path.len();
        let mut bundle = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path,
            &doc_sha,
            Some(&schema_sha),
            "2026-12-27T17:00:00Z",
        )
        .unwrap();
        bundle.nullifier = bundle.nullifier.to_ascii_uppercase();
        assert_eq!(
            verify_identity_poc(
                &bundle,
                &VerifierPolicy {
                    expected_issuer: "secondfactor.ai",
                    trusted_merkle_root: &root,
                    expected_tree_depth: depth,
                    expected_doc_sha256: &doc_sha,
                    expected_form_schema_sha256: Some(&schema_sha),
                },
            )
            .unwrap_err(),
            ZkpError::InvalidDigest("nullifier")
        );

        // Non-ASCII multi-byte nullifier must never panic display_stamp.
        bundle.nullifier = "नमूना-नमूना-नमूना".into();
        bundle.issuer = "issuer\n\u{202E}evil".into();
        let stamp = bundle.display_stamp();
        assert!(!stamp.contains('\n'));
        assert!(!stamp.contains('\u{202E}'));
    }

    #[test]
    fn single_byte_pdf_change_and_unknown_sibling_field_fail() {
        let (root, path, doc_sha, schema_sha) = sample_setup();
        let depth = path.len();
        let bundle = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path,
            &doc_sha,
            Some(&schema_sha),
            "2026-12-27T17:00:00Z",
        )
        .unwrap();
        let tampered_sha = pdf_sha256_hex(b"%PDF-1.4 synthetic dod");
        assert_eq!(
            verify_identity_poc(
                &bundle,
                &VerifierPolicy {
                    expected_issuer: "secondfactor.ai",
                    trusted_merkle_root: &root,
                    expected_tree_depth: depth,
                    expected_doc_sha256: &tampered_sha,
                    expected_form_schema_sha256: Some(&schema_sha),
                },
            )
            .unwrap_err(),
            ZkpError::DocumentHashMismatch
        );

        let bad_sibling = format!(r#"{{"hash":"{}","is_left":false,"extra":1}}"#, "a".repeat(64));
        assert!(serde_json::from_str::<MerkleSibling>(&bad_sibling).is_err());
    }

    #[test]
    fn nullifier_is_deterministic_per_doc_and_differs_across_docs() {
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
        )
        .unwrap();
        let b2 = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path.clone(),
            &doc_a,
            Some(&schema_sha),
            "2026-12-27T17:05:00Z",
        )
        .unwrap();
        let b3 = prove_identity_poc(
            "secondfactor.ai",
            b"synthetic-user-b",
            &root,
            path,
            &doc_b,
            Some(&schema_sha),
            "2026-12-27T17:00:00Z",
        )
        .unwrap();
        assert_eq!(b1.nullifier, b2.nullifier);
        assert_ne!(b1.nullifier, b3.nullifier);
    }
}
