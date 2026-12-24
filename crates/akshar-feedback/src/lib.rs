//! Storage-agnostic human-feedback, consensus state-machine, annotator trust,
//! dataset license gating, and leak-free document splitting rules for `akshar`.
//!
//! This crate is 100% pure Rust and Wasm-safe (no filesystem, network, or SQLite dependencies).

#![forbid(unsafe_code)]

use akshar_types::{ArenaCandidateChoice, DomainTag, FailureTag, VerificationState};
use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

/// Minimum allowed annotator trust score.
pub const MIN_TRUST_SCORE: f64 = 0.1;
/// Maximum allowed annotator trust score.
pub const MAX_TRUST_SCORE: f64 = 1.0;
/// Initial trust score assigned to new anonymous annotator sessions.
pub const DEFAULT_TRUST_SCORE: f64 = 0.85;
/// Minimum session trust score required for a vote to count toward consensus.
pub const TRUST_GATE_THRESHOLD: f64 = 0.65;
/// Number of distinct trusted sessions that must agree to promote a block to `VerifiedGold`.
pub const CONSENSUS_K: usize = 2;
/// Trust delta applied when a session answers a hidden honeypot correctly.
pub const HONEYPOT_PASS_DELTA: f64 = 0.10;
/// Trust delta applied when a session answers a hidden honeypot incorrectly.
pub const HONEYPOT_FAIL_DELTA: f64 = -0.50;
/// Current schema version for [`HfPreferenceRecordV2`].
pub const HF_PREFERENCE_SCHEMA_V2: u32 = 2;

const fn default_hf_schema_v2() -> u32 {
    HF_PREFERENCE_SCHEMA_V2
}

/// Typed domain errors returned by feedback validation and [`FeedbackStore`] implementations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FeedbackError {
    #[error(
        "public export blocked for document {document_sha256}: license_tag '{license_tag}' does not permit public export"
    )]
    LicenseDenied {
        document_sha256: String,
        license_tag: LicenseTag,
    },
    #[error(
        "public export blocked for document {document_sha256}: doc_domain 'private' does not permit public export"
    )]
    PrivateDomainDenied { document_sha256: String },
    #[error("invalid consensus state transition from '{from}' to '{to}'")]
    InvalidTransition {
        from: ConsensusState,
        to: ConsensusState,
    },
    #[error("block '{block_id}' is immutable verified_gold and rejects ordinary votes")]
    ImmutableVerifiedGold { block_id: String },
    #[error("duplicate vote rejected for block '{block_id}' by session '{session_hash}'")]
    DuplicateVote {
        block_id: String,
        session_hash: String,
    },
    #[error("{entity} '{id}' not found")]
    NotFound { entity: &'static str, id: String },
    #[error("feedback storage error: {0}")]
    Storage(String),
}

/// Consensus lifecycle state for a document block.
///
/// Allowed ordinary transitions:
/// - `Unverified` -> `NeedsReview` | `ConsensusPending`
/// - `NeedsReview` -> `ConsensusPending`
/// - `ConsensusPending` -> `ConsensusPending` | `VerifiedGold`
/// - `VerifiedGold` -> *(none — terminal/immutable against ordinary votes)*
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsensusState {
    #[default]
    Unverified,
    NeedsReview,
    ConsensusPending,
    VerifiedGold,
}

impl ConsensusState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unverified => "unverified",
            Self::NeedsReview => "needs_review",
            Self::ConsensusPending => "consensus_pending",
            Self::VerifiedGold => "verified_gold",
        }
    }

    /// Parse canonical or legacy SQLite `verification_state` values.
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "needs_review" | "needs_arena" => Self::NeedsReview,
            "consensus_pending" | "proposed" => Self::ConsensusPending,
            "verified_gold" => Self::VerifiedGold,
            _ => Self::Unverified,
        }
    }

    pub const fn from_verification_state(state: VerificationState) -> Self {
        match state {
            VerificationState::Unverified => Self::Unverified,
            VerificationState::NeedsArena => Self::NeedsReview,
            VerificationState::Proposed => Self::ConsensusPending,
            VerificationState::VerifiedGold => Self::VerifiedGold,
        }
    }

    pub const fn to_verification_state(self) -> VerificationState {
        match self {
            Self::Unverified => VerificationState::Unverified,
            Self::NeedsReview => VerificationState::NeedsArena,
            Self::ConsensusPending => VerificationState::Proposed,
            Self::VerifiedGold => VerificationState::VerifiedGold,
        }
    }

    /// Returns `true` if an ordinary consensus workflow may move from `self` to `next`.
    ///
    /// `VerifiedGold` is strictly terminal/immutable against ordinary transitions.
    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Unverified, Self::NeedsReview | Self::ConsensusPending)
                | (Self::NeedsReview, Self::ConsensusPending)
                | (Self::ConsensusPending, Self::ConsensusPending | Self::VerifiedGold)
        )
    }

    pub const fn is_immutable(self) -> bool {
        matches!(self, Self::VerifiedGold)
    }
}

impl fmt::Display for ConsensusState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Source provenance license tag controlling whether records may leave local storage.
///
/// Defaults to [`LicenseTag::Private`] (fail-closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LicenseTag {
    Synthetic,
    PublicDomain,
    RestrictedLocal,
    #[default]
    Private,
}

impl LicenseTag {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Synthetic => "synthetic",
            Self::PublicDomain => "public_domain",
            Self::RestrictedLocal => "restricted_local",
            Self::Private => "private",
        }
    }

    /// Strict parser returning `None` for unrecognized license strings.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "synthetic" => Some(Self::Synthetic),
            "public_domain" => Some(Self::PublicDomain),
            "restricted_local" => Some(Self::RestrictedLocal),
            "private" => Some(Self::Private),
            _ => None,
        }
    }

    /// Lossy parser that **fails closed** to [`LicenseTag::Private`] on unknown values.
    pub fn from_str_lossy(s: &str) -> Self {
        Self::parse(s).unwrap_or(Self::Private)
    }

    /// Only `Synthetic` and `PublicDomain` data may be included in public/Hugging Face exports.
    pub const fn allows_public_export(self) -> bool {
        matches!(self, Self::Synthetic | Self::PublicDomain)
    }
}

impl fmt::Display for LicenseTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Deterministic dataset split assigned strictly by `document_sha256`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DatasetSplit {
    Train,
    Val,
    Test,
}

impl DatasetSplit {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Train => "train",
            Self::Val => "val",
            Self::Test => "test",
        }
    }
}

impl fmt::Display for DatasetSplit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Deterministically assign a `Train` (~80%) / `Val` (~10%) / `Test` (~10%) split from a
/// document SHA-256 string.
///
/// Grouping strictly by document hash ensures blocks or pages from the same document can never
/// leak across splits. Uses a platform-independent FNV-1a + SplitMix64 hash so assignments remain
/// stable across Rust versions and architectures (including `wasm32`).
pub fn assign_split_by_doc_sha256(sha256: &str) -> DatasetSplit {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in sha256.trim().bytes() {
        hash ^= u64::from(byte.to_ascii_lowercase());
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    // SplitMix64 finalizer for strong bit avalanche even on sequential synthetic IDs.
    let mut z = hash;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;

    match z % 100 {
        0..80 => DatasetSplit::Train,
        80..90 => DatasetSplit::Val,
        _ => DatasetSplit::Test,
    }
}

/// Version 2 Hugging Face multimodal preference/SFT record with provenance, license gating,
/// leak-free split metadata, model/prompt versioning, and Akshara error tags.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HfPreferenceRecordV2 {
    #[serde(default = "default_hf_schema_v2")]
    pub schema_version: u32,
    pub image_path: String,
    pub doc_domain: DomainTag,
    pub raw_pdf_span: String,
    pub prompt: String,
    pub chosen_text: String,
    pub rejected_text: String,
    pub normalized_edit_distance: f32,
    pub failure_tags: Vec<FailureTag>,
    pub annotator_agreement: usize,
    pub document_sha256: String,
    pub license_tag: LicenseTag,
    pub split: DatasetSplit,
    pub model_id: Option<String>,
    pub prompt_version: String,
    pub akshara_error_tags: Vec<String>,
    pub crop_sha256: String,
}

/// Enforce that every record in a public/Hugging Face export batch carries an exportable
/// license tag (`synthetic` or `public_domain`) and is not tagged with `doc_domain: private`.
pub fn enforce_export_license_gate(records: &[HfPreferenceRecordV2]) -> Result<(), FeedbackError> {
    for record in records {
        if record.doc_domain == DomainTag::Private {
            return Err(FeedbackError::PrivateDomainDenied {
                document_sha256: record.document_sha256.clone(),
            });
        }
        if !record.license_tag.allows_public_export() {
            return Err(FeedbackError::LicenseDenied {
                document_sha256: record.document_sha256.clone(),
                license_tag: record.license_tag,
            });
        }
    }
    Ok(())
}

/// Update an annotator session's trust score from a hidden honeypot outcome, bounded strictly
/// to `[0.1, 1.0]`. Non-finite inputs reset to [`DEFAULT_TRUST_SCORE`] before applying the delta.
pub fn update_annotator_trust(prev_trust: f64, honeypot_passed: bool) -> f64 {
    let base = if prev_trust.is_finite() {
        prev_trust.clamp(MIN_TRUST_SCORE, MAX_TRUST_SCORE)
    } else {
        DEFAULT_TRUST_SCORE
    };
    let delta = if honeypot_passed {
        HONEYPOT_PASS_DELTA
    } else {
        HONEYPOT_FAIL_DELTA
    };
    (base + delta).clamp(MIN_TRUST_SCORE, MAX_TRUST_SCORE)
}

/// Minimal block state snapshot required by consensus engines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsensusBlockSnapshot {
    pub block_id: String,
    pub state: ConsensusState,
    pub current_unicode_text: String,
    pub is_honeypot: bool,
    pub honeypot_gold_text: Option<String>,
}

/// Annotator session trust metrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotatorSessionSnapshot {
    pub session_hash: String,
    pub honeypots_seen: u64,
    pub honeypots_passed: u64,
    pub trust_score: f64,
    pub total_votes: u64,
}

/// Normalized vote submission independent of HTTP/database transport types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoteSubmission {
    pub block_id: String,
    pub session_hash: String,
    pub candidate_chosen: ArenaCandidateChoice,
    pub proposed_text: String,
    pub font_override: Option<String>,
    pub failure_tags: Vec<FailureTag>,
    pub created_at_rfc3339: String,
}

/// Outcome returned by [`FeedbackStore::record_vote`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoteOutcome {
    pub accepted: bool,
    pub promoted_to_gold: bool,
    pub new_state: ConsensusState,
    pub session_trust_score: f64,
    pub agreement_count: usize,
}

/// Aggregate feedback/consensus counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackStats {
    pub total_blocks: usize,
    pub needs_review: usize,
    pub consensus_pending: usize,
    pub verified_gold: usize,
    pub total_votes: usize,
    pub active_sessions: usize,
}

/// Storage-agnostic persistence interface for feedback & consensus workflows.
pub trait FeedbackStore {
    fn get_block(&self, block_id: &str) -> Result<Option<ConsensusBlockSnapshot>, FeedbackError>;

    fn get_session(
        &self,
        session_hash: &str,
    ) -> Result<Option<AnnotatorSessionSnapshot>, FeedbackError>;

    fn record_vote(&self, vote: &VoteSubmission) -> Result<VoteOutcome, FeedbackError>;

    fn count_trusted_agreements(
        &self,
        block_id: &str,
        proposed_text: &str,
        min_trust: f64,
    ) -> Result<usize, FeedbackError>;

    fn feedback_stats(&self) -> Result<FeedbackStats, FeedbackError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};

    fn sample_record(doc_sha256: &str, license_tag: LicenseTag) -> HfPreferenceRecordV2 {
        HfPreferenceRecordV2 {
            schema_version: HF_PREFERENCE_SCHEMA_V2,
            image_path: "crops/abc123.png".to_string(),
            doc_domain: DomainTag::Rajpatra,
            raw_pdf_span: "g]kfn".to_string(),
            prompt: "Transcribe verbatim.".to_string(),
            chosen_text: "नेपाल".to_string(),
            rejected_text: "नपाल".to_string(),
            normalized_edit_distance: 0.2,
            failure_tags: vec![FailureTag::BrokenConjunct],
            annotator_agreement: 2,
            document_sha256: doc_sha256.to_string(),
            license_tag,
            split: assign_split_by_doc_sha256(doc_sha256),
            model_id: Some("vlm-test-1".to_string()),
            prompt_version: "v2.0".to_string(),
            akshara_error_tags: vec!["matra_order".to_string()],
            crop_sha256: "abc123".to_string(),
        }
    }

    #[test]
    fn consensus_state_transition_matrix_is_strict() {
        use ConsensusState::*;
        let states = [Unverified, NeedsReview, ConsensusPending, VerifiedGold];
        let allowed = |from: ConsensusState, to: ConsensusState| -> bool {
            matches!(
                (from, to),
                (Unverified, NeedsReview)
                    | (Unverified, ConsensusPending)
                    | (NeedsReview, ConsensusPending)
                    | (ConsensusPending, ConsensusPending)
                    | (ConsensusPending, VerifiedGold)
            )
        };

        for from in states {
            for to in states {
                assert_eq!(
                    from.can_transition_to(to),
                    allowed(from, to),
                    "unexpected transition result for {from} -> {to}"
                );
            }
            assert_eq!(from.is_immutable(), from == VerifiedGold);
        }
    }

    #[test]
    fn consensus_state_maps_legacy_and_verification_state_values() {
        assert_eq!(ConsensusState::from_str_lossy("needs_arena"), ConsensusState::NeedsReview);
        assert_eq!(ConsensusState::from_str_lossy("needs_review"), ConsensusState::NeedsReview);
        assert_eq!(ConsensusState::from_str_lossy("proposed"), ConsensusState::ConsensusPending);
        assert_eq!(
            ConsensusState::from_str_lossy("consensus_pending"),
            ConsensusState::ConsensusPending
        );
        assert_eq!(ConsensusState::from_str_lossy("verified_gold"), ConsensusState::VerifiedGold);
        assert_eq!(ConsensusState::from_str_lossy("unknown"), ConsensusState::Unverified);

        for vs in [
            VerificationState::Unverified,
            VerificationState::NeedsArena,
            VerificationState::Proposed,
            VerificationState::VerifiedGold,
        ] {
            assert_eq!(
                ConsensusState::from_verification_state(vs).to_verification_state(),
                vs
            );
        }
    }

    #[test]
    fn license_tag_defaults_and_fails_closed_to_private() {
        assert_eq!(LicenseTag::default(), LicenseTag::Private);
        assert!(LicenseTag::Synthetic.allows_public_export());
        assert!(LicenseTag::PublicDomain.allows_public_export());
        assert!(!LicenseTag::RestrictedLocal.allows_public_export());
        assert!(!LicenseTag::Private.allows_public_export());

        assert_eq!(LicenseTag::parse("synthetic"), Some(LicenseTag::Synthetic));
        assert_eq!(LicenseTag::parse("PUBLIC_DOMAIN"), Some(LicenseTag::PublicDomain));
        assert_eq!(LicenseTag::parse("restricted_local"), Some(LicenseTag::RestrictedLocal));
        assert_eq!(LicenseTag::parse("private"), Some(LicenseTag::Private));
        assert_eq!(LicenseTag::parse("unknown_tag"), None);
        assert_eq!(LicenseTag::from_str_lossy("bogus"), LicenseTag::Private);

        let json = serde_json::to_string(&LicenseTag::RestrictedLocal).unwrap();
        assert_eq!(json, "\"restricted_local\"");
        let parsed: LicenseTag = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, LicenseTag::RestrictedLocal);
    }

    #[test]
    fn export_license_gate_blocks_private_and_restricted_local() {
        assert!(enforce_export_license_gate(&[]).is_ok());

        let allowed = vec![
            sample_record("doc-1", LicenseTag::Synthetic),
            sample_record("doc-2", LicenseTag::PublicDomain),
        ];
        assert!(enforce_export_license_gate(&allowed).is_ok());

        let with_private = vec![
            sample_record("doc-1", LicenseTag::Synthetic),
            sample_record("doc-priv", LicenseTag::Private),
        ];
        assert_eq!(
            enforce_export_license_gate(&with_private),
            Err(FeedbackError::LicenseDenied {
                document_sha256: "doc-priv".to_string(),
                license_tag: LicenseTag::Private,
            })
        );

        let with_restricted = vec![
            sample_record("doc-2", LicenseTag::PublicDomain),
            sample_record("doc-eap", LicenseTag::RestrictedLocal),
        ];
        assert_eq!(
            enforce_export_license_gate(&with_restricted),
            Err(FeedbackError::LicenseDenied {
                document_sha256: "doc-eap".to_string(),
                license_tag: LicenseTag::RestrictedLocal,
            })
        );

        let mut private_domain = sample_record("doc-priv-dom", LicenseTag::Synthetic);
        private_domain.doc_domain = DomainTag::Private;
        assert_eq!(
            enforce_export_license_gate(&[private_domain]),
            Err(FeedbackError::PrivateDomainDenied {
                document_sha256: "doc-priv-dom".to_string(),
            })
        );
    }

    #[test]
    fn split_assignment_is_deterministic_case_insensitive_and_balanced() {
        let sha_lower = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let sha_upper = "  E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855  ";
        assert_eq!(
            assign_split_by_doc_sha256(sha_lower),
            assign_split_by_doc_sha256(sha_upper)
        );

        // Multiple records sharing the same document SHA always receive the same split.
        let r1 = sample_record(sha_lower, LicenseTag::PublicDomain);
        let r2 = sample_record(sha_upper, LicenseTag::PublicDomain);
        assert_eq!(r1.split, r2.split);

        let mut train = 0usize;
        let mut val = 0usize;
        let mut test = 0usize;
        for i in 0..1000usize {
            let synthetic_sha = format!("{i:064x}");
            match assign_split_by_doc_sha256(&synthetic_sha) {
                DatasetSplit::Train => train += 1,
                DatasetSplit::Val => val += 1,
                DatasetSplit::Test => test += 1,
            }
        }
        assert!(train > 700 && train < 900, "unexpected train count: {train}");
        assert!(val > 50 && val < 150, "unexpected val count: {val}");
        assert!(test > 50 && test < 150, "unexpected test count: {test}");
        assert_eq!(train + val + test, 1000);
    }

    #[test]
    fn annotator_trust_updates_stay_bounded_and_drop_below_gate_on_failure() {
        let after_pass = update_annotator_trust(DEFAULT_TRUST_SCORE, true);
        assert!((after_pass - 0.95).abs() < 1e-9);
        assert_eq!(update_annotator_trust(after_pass, true), MAX_TRUST_SCORE);
        assert_eq!(update_annotator_trust(1.5, true), MAX_TRUST_SCORE);

        let after_fail = update_annotator_trust(DEFAULT_TRUST_SCORE, false);
        assert!((after_fail - 0.35).abs() < 1e-9);
        assert!(after_fail < TRUST_GATE_THRESHOLD);
        assert_eq!(update_annotator_trust(after_fail, false), MIN_TRUST_SCORE);
        assert_eq!(update_annotator_trust(-5.0, false), MIN_TRUST_SCORE);

        assert!((update_annotator_trust(f64::NAN, true) - 0.95).abs() < 1e-9);
        assert!((update_annotator_trust(f64::INFINITY, false) - 0.35).abs() < 1e-9);
    }

    #[test]
    fn hf_preference_record_v2_round_trips_json() {
        let rec = sample_record("0123456789abcdef", LicenseTag::Synthetic);
        let json = serde_json::to_string(&rec).unwrap();
        let decoded: HfPreferenceRecordV2 = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, rec);
        assert_eq!(decoded.schema_version, HF_PREFERENCE_SCHEMA_V2);
        assert_eq!(decoded.crop_sha256, "abc123");
        assert_eq!(decoded.prompt_version, "v2.0");
        assert_eq!(decoded.model_id.as_deref(), Some("vlm-test-1"));
        assert_eq!(decoded.akshara_error_tags, vec!["matra_order"]);
    }

    #[derive(Default)]
    struct InMemoryFeedbackStore {
        blocks: RefCell<HashMap<String, ConsensusBlockSnapshot>>,
        sessions: RefCell<HashMap<String, AnnotatorSessionSnapshot>>,
        votes: RefCell<HashMap<(String, String), String>>,
    }

    impl FeedbackStore for InMemoryFeedbackStore {
        fn get_block(
            &self,
            block_id: &str,
        ) -> Result<Option<ConsensusBlockSnapshot>, FeedbackError> {
            Ok(self.blocks.borrow().get(block_id).cloned())
        }

        fn get_session(
            &self,
            session_hash: &str,
        ) -> Result<Option<AnnotatorSessionSnapshot>, FeedbackError> {
            Ok(self.sessions.borrow().get(session_hash).cloned())
        }

        fn record_vote(&self, vote: &VoteSubmission) -> Result<VoteOutcome, FeedbackError> {
            let mut blocks = self.blocks.borrow_mut();
            let block = blocks.get_mut(&vote.block_id).ok_or_else(|| FeedbackError::NotFound {
                entity: "block",
                id: vote.block_id.clone(),
            })?;
            if !block.is_honeypot && block.state.is_immutable() {
                return Err(FeedbackError::ImmutableVerifiedGold {
                    block_id: vote.block_id.clone(),
                });
            }
            let key = (vote.block_id.clone(), vote.session_hash.clone());
            let mut votes = self.votes.borrow_mut();
            if votes.contains_key(&key) {
                return Err(FeedbackError::DuplicateVote {
                    block_id: vote.block_id.clone(),
                    session_hash: vote.session_hash.clone(),
                });
            }
            let proposed = vote.proposed_text.trim().to_string();
            votes.insert(key, proposed.clone());
            drop(votes);

            let mut sessions = self.sessions.borrow_mut();
            let session = sessions
                .entry(vote.session_hash.clone())
                .or_insert_with(|| AnnotatorSessionSnapshot {
                    session_hash: vote.session_hash.clone(),
                    honeypots_seen: 0,
                    honeypots_passed: 0,
                    trust_score: DEFAULT_TRUST_SCORE,
                    total_votes: 0,
                });
            session.total_votes += 1;
            let trust = if block.is_honeypot {
                let gold = block
                    .honeypot_gold_text
                    .as_deref()
                    .unwrap_or(&block.current_unicode_text)
                    .trim();
                let passed = proposed == gold;
                session.honeypots_seen += 1;
                if passed {
                    session.honeypots_passed += 1;
                }
                session.trust_score = update_annotator_trust(session.trust_score, passed);
                session.trust_score
            } else {
                session.trust_score
            };
            drop(sessions);

            if block.is_honeypot {
                return Ok(VoteOutcome {
                    accepted: true,
                    promoted_to_gold: false,
                    new_state: block.state,
                    session_trust_score: trust,
                    agreement_count: 0,
                });
            }

            let agreement_count =
                self.count_trusted_agreements(&vote.block_id, &proposed, TRUST_GATE_THRESHOLD)?;
            let (promoted, next_state) = if agreement_count >= CONSENSUS_K {
                let staged = if matches!(
                    block.state,
                    ConsensusState::Unverified | ConsensusState::NeedsReview
                ) {
                    if !block.state.can_transition_to(ConsensusState::ConsensusPending) {
                        return Err(FeedbackError::InvalidTransition {
                            from: block.state,
                            to: ConsensusState::ConsensusPending,
                        });
                    }
                    ConsensusState::ConsensusPending
                } else {
                    block.state
                };
                if !staged.can_transition_to(ConsensusState::VerifiedGold) {
                    return Err(FeedbackError::InvalidTransition {
                        from: staged,
                        to: ConsensusState::VerifiedGold,
                    });
                }
                block.state = ConsensusState::VerifiedGold;
                block.current_unicode_text = proposed;
                (true, ConsensusState::VerifiedGold)
            } else {
                if !block.state.can_transition_to(ConsensusState::ConsensusPending) {
                    return Err(FeedbackError::InvalidTransition {
                        from: block.state,
                        to: ConsensusState::ConsensusPending,
                    });
                }
                block.state = ConsensusState::ConsensusPending;
                (false, ConsensusState::ConsensusPending)
            };

            Ok(VoteOutcome {
                accepted: true,
                promoted_to_gold: promoted,
                new_state: next_state,
                session_trust_score: trust,
                agreement_count,
            })
        }

        fn count_trusted_agreements(
            &self,
            block_id: &str,
            proposed_text: &str,
            min_trust: f64,
        ) -> Result<usize, FeedbackError> {
            let sessions = self.sessions.borrow();
            let votes = self.votes.borrow();
            let agreeing: HashSet<&str> = votes
                .iter()
                .filter_map(|((bid, sh), text)| {
                    if bid == block_id
                        && text == proposed_text
                        && sessions
                            .get(sh)
                            .is_some_and(|s| s.trust_score >= min_trust)
                    {
                        Some(sh.as_str())
                    } else {
                        None
                    }
                })
                .collect();
            Ok(agreeing.len())
        }

        fn feedback_stats(&self) -> Result<FeedbackStats, FeedbackError> {
            let blocks = self.blocks.borrow();
            let mut needs_review = 0;
            let mut consensus_pending = 0;
            let mut verified_gold = 0;
            let mut total_blocks = 0;
            for b in blocks.values().filter(|b| !b.is_honeypot) {
                total_blocks += 1;
                match b.state {
                    ConsensusState::Unverified | ConsensusState::NeedsReview => needs_review += 1,
                    ConsensusState::ConsensusPending => consensus_pending += 1,
                    ConsensusState::VerifiedGold => verified_gold += 1,
                }
            }
            Ok(FeedbackStats {
                total_blocks,
                needs_review,
                consensus_pending,
                verified_gold,
                total_votes: self.votes.borrow().len(),
                active_sessions: self.sessions.borrow().len(),
            })
        }
    }

    #[test]
    fn in_memory_feedback_store_enforces_consensus_and_immutability() {
        let store = InMemoryFeedbackStore::default();
        store.blocks.borrow_mut().insert(
            "b1".to_string(),
            ConsensusBlockSnapshot {
                block_id: "b1".to_string(),
                state: ConsensusState::NeedsReview,
                current_unicode_text: "नेपाल".to_string(),
                is_honeypot: false,
                honeypot_gold_text: None,
            },
        );

        let mk_vote = |session: &str, text: &str| VoteSubmission {
            block_id: "b1".to_string(),
            session_hash: session.to_string(),
            candidate_chosen: ArenaCandidateChoice::CustomEdit,
            proposed_text: text.to_string(),
            font_override: None,
            failure_tags: vec![],
            created_at_rfc3339: "2026-01-01T00:00:00Z".to_string(),
        };

        let r1 = store.record_vote(&mk_vote("s1", "नेपाल सरकार")).unwrap();
        assert!(!r1.promoted_to_gold);
        assert_eq!(r1.new_state, ConsensusState::ConsensusPending);
        assert_eq!(r1.agreement_count, 1);

        assert_eq!(
            store.record_vote(&mk_vote("s1", "नेपाल सरकार")),
            Err(FeedbackError::DuplicateVote {
                block_id: "b1".to_string(),
                session_hash: "s1".to_string(),
            })
        );

        let r2 = store.record_vote(&mk_vote("s2", "नेपाल सरकार")).unwrap();
        assert!(r2.promoted_to_gold);
        assert_eq!(r2.new_state, ConsensusState::VerifiedGold);
        assert_eq!(r2.agreement_count, 2);

        assert_eq!(
            store.record_vote(&mk_vote("s3", "गलत पाठ")),
            Err(FeedbackError::ImmutableVerifiedGold {
                block_id: "b1".to_string(),
            })
        );

        let stats = store.feedback_stats().unwrap();
        assert_eq!(stats.verified_gold, 1);
        assert_eq!(stats.total_votes, 2);
        assert_eq!(stats.active_sessions, 2);

        // Regression test for P1: block reset to Unverified with a pre-existing vote must step
        // through ConsensusPending and still reach VerifiedGold on the 2nd agreeing vote.
        store.blocks.borrow_mut().insert(
            "b2".to_string(),
            ConsensusBlockSnapshot {
                block_id: "b2".to_string(),
                state: ConsensusState::Unverified,
                current_unicode_text: "संविधान".to_string(),
                is_honeypot: false,
                honeypot_gold_text: None,
            },
        );
        store
            .votes
            .borrow_mut()
            .insert(("b2".to_string(), "s1".to_string()), "नेपालको संविधान".to_string());
        let promoted = store
            .record_vote(&VoteSubmission {
                block_id: "b2".to_string(),
                session_hash: "s2".to_string(),
                candidate_chosen: ArenaCandidateChoice::CustomEdit,
                proposed_text: "नेपालको संविधान".to_string(),
                font_override: None,
                failure_tags: vec![],
                created_at_rfc3339: "2026-01-01T00:00:00Z".to_string(),
            })
            .unwrap();
        assert!(promoted.promoted_to_gold);
        assert_eq!(promoted.new_state, ConsensusState::VerifiedGold);
        assert_eq!(promoted.agreement_count, 2);
    }
}
