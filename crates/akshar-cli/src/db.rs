use akshar_feedback::{
    CONSENSUS_K, ConsensusState, DEFAULT_TRUST_SCORE, FeedbackError, TRUST_GATE_THRESHOLD,
    update_annotator_trust,
};
use akshar_llm::LlmConfig;
use akshar_pdf::{ExtractedDocument, FormSchema, FormSchemaSummary};
use akshar_transcode::{CompiledSearchQuery, SearchOptions};
use akshar_types::{
    ApiFormat, ArenaCandidateChoice, ArenaStatsDto, ArenaTaskDto, ArenaVoteRequest,
    ArenaVoteResponse, BBox, BlockDto, BlockStyle, BsDateMention, DocumentDetail, DocumentSummary,
    DomainTag, FailureTag, FontAuditEntry, LegacyFont, PORTABLE_STATE_SCHEMA_VERSION, PageDetail,
    PageSummary, PortableDocumentState, RevisionDto, SearchHitDto, UpdateBlockRequest,
    UpdateDocumentMetaRequest, UpdateSettingsRequest, VerificationState, aggregate_document_fonts,
    devanagari_digits_to_ascii, extract_bs_dates,
};
use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

pub struct Database {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone)]
pub struct ExportFeedbackRow {
    pub block_id: String,
    pub document_id: String,
    pub pdf_path: String,
    pub page_number: usize,
    pub domain_tag: DomainTag,
    pub bbox: BBox,
    pub raw_text: String,
    pub font_name: String,
    pub font_fingerprint: String,
    pub transcoded_text: String,
    pub vision_ocr_text: Option<String>,
    pub current_unicode_text: String,
    pub font_override: Option<String>,
    pub failure_tags: Vec<FailureTag>,
    pub agreement_count: usize,
}

impl Database {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create db directory {}", parent.display()))?;
        }
        let conn = Connection::open(db_path)
            .with_context(|| format!("failed to open sqlite db at {}", db_path.display()))?;
        let db = Self {
            conn: Mutex::new(conn),
        };
        db.init_schema()?;
        Ok(db)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 5000;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS documents (
                id TEXT PRIMARY KEY,
                filename TEXT NOT NULL,
                sha256 TEXT NOT NULL,
                domain_tag TEXT NOT NULL DEFAULT 'private',
                license_tag TEXT NOT NULL DEFAULT 'private',
                is_gold_honeypot_doc INTEGER NOT NULL DEFAULT 0,
                page_count INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'ingested',
                bs_dates_json TEXT NOT NULL DEFAULT '[]',
                tags_json TEXT NOT NULL DEFAULT '[]',
                notes TEXT NOT NULL DEFAULT '',
                pdf_path TEXT NOT NULL,
                source_url TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS pages (
                id TEXT PRIMARY KEY,
                document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                page_number INTEGER NOT NULL,
                extraction_mode TEXT NOT NULL DEFAULT 'native_spans',
                font_audit_json TEXT NOT NULL DEFAULT '[]',
                approved INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS blocks (
                id TEXT PRIMARY KEY,
                page_id TEXT NOT NULL REFERENCES pages(id) ON DELETE CASCADE,
                block_order INTEGER NOT NULL,
                bbox_json TEXT NOT NULL,
                raw_text TEXT NOT NULL,
                font_name TEXT NOT NULL,
                font_fingerprint TEXT NOT NULL DEFAULT '',
                transcoded_text TEXT NOT NULL,
                vision_ocr_text TEXT,
                current_unicode_text TEXT NOT NULL,
                english_text TEXT,
                confidence_score REAL NOT NULL DEFAULT 1.0,
                verification_state TEXT NOT NULL DEFAULT 'unverified',
                is_honeypot INTEGER NOT NULL DEFAULT 0,
                honeypot_gold_text TEXT,
                style_json TEXT NOT NULL DEFAULT ''
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS blocks_fts_v2 USING fts5(
                block_id UNINDEXED,
                current_unicode_text,
                norm_text,
                english_text,
                tokenize="unicode61 remove_diacritics 0 tokenchars 'ािीोौःऻॅॉॎॏँं़ुूृेै्-/'"
            );

            CREATE TABLE IF NOT EXISTS revisions (
                id TEXT PRIMARY KEY,
                block_id TEXT NOT NULL REFERENCES blocks(id) ON DELETE CASCADE,
                previous_text TEXT NOT NULL,
                new_text TEXT NOT NULL,
                font_override TEXT,
                reason TEXT NOT NULL DEFAULT 'edit',
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS annotator_sessions (
                session_hash TEXT PRIMARY KEY,
                honeypots_seen INTEGER NOT NULL DEFAULT 0,
                honeypots_passed INTEGER NOT NULL DEFAULT 0,
                trust_score REAL NOT NULL DEFAULT 0.85,
                total_votes INTEGER NOT NULL DEFAULT 0,
                last_active_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS crowd_votes (
                id TEXT PRIMARY KEY,
                block_id TEXT NOT NULL REFERENCES blocks(id) ON DELETE CASCADE,
                session_hash TEXT NOT NULL REFERENCES annotator_sessions(session_hash),
                candidate_chosen TEXT NOT NULL,
                proposed_text TEXT NOT NULL,
                font_override TEXT,
                failure_tags_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS form_schemas (
                pdf_sha256 TEXT PRIMARY KEY CHECK (
                    length(pdf_sha256) = 64
                    AND pdf_sha256 = lower(pdf_sha256)
                    AND pdf_sha256 NOT GLOB '*[^0-9a-f]*'
                ),
                title TEXT NOT NULL,
                page_count INTEGER NOT NULL CHECK (page_count >= 1),
                field_count INTEGER NOT NULL CHECK (field_count >= 0),
                schema_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_pages_doc ON pages(document_id, page_number);
            CREATE INDEX IF NOT EXISTS idx_blocks_page ON blocks(page_id, block_order);
            CREATE INDEX IF NOT EXISTS idx_blocks_page_ver ON blocks(page_id, verification_state);
            CREATE INDEX IF NOT EXISTS idx_blocks_state ON blocks(verification_state, confidence_score);
            CREATE INDEX IF NOT EXISTS idx_votes_block ON crowd_votes(block_id);
            "#,
        )?;

        // Idempotent schema migrations for existing SQLite databases
        let _ = conn.execute("ALTER TABLE documents ADD COLUMN source_url TEXT", []);
        if !table_has_column(&conn, "documents", "license_tag")? {
            conn.execute(
                "ALTER TABLE documents ADD COLUMN license_tag TEXT NOT NULL DEFAULT 'private'",
                [],
            )?;
        }
        let _ = conn.execute("ALTER TABLE pages ADD COLUMN width_pt REAL NOT NULL DEFAULT 595.0", []);
        let _ = conn.execute("ALTER TABLE pages ADD COLUMN height_pt REAL NOT NULL DEFAULT 842.0", []);
        let _ = conn.execute("ALTER TABLE blocks ADD COLUMN style_json TEXT NOT NULL DEFAULT ''", []);

        // Issue #42: safely deduplicate any pre-existing duplicate crowd votes (keeping the
        // earliest vote per (block_id, session_hash)) before enforcing UNIQUE index.
        conn.execute(
            "DELETE FROM crowd_votes
             WHERE rowid NOT IN (
                 SELECT MIN(rowid)
                 FROM crowd_votes
                 GROUP BY block_id, session_hash
             )",
            [],
        )?;
        conn.execute(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_votes_unique_session
             ON crowd_votes(block_id, session_hash)",
            [],
        )?;

        // Backfill inferred BlockStyle for existing blocks that have empty style_json
        backfill_missing_block_styles(&conn)?;

        // Backfill blocks_fts_v2 on existing DBs if empty while blocks exist
        let fts_count: i64 =
            conn.query_row("SELECT COUNT(*) FROM blocks_fts_v2", [], |r| r.get(0))?;
        let blk_count: i64 = conn.query_row("SELECT COUNT(*) FROM blocks", [], |r| r.get(0))?;
        if fts_count == 0 && blk_count > 0 {
            let mut stmt = conn.prepare(
                "SELECT id, current_unicode_text, IFNULL(english_text, '') FROM blocks",
            )?;
            let rows: Vec<(String, String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (bid, uni, en) in rows {
                let norm = normalize_search_text(&uni);
                conn.execute(
                    "INSERT INTO blocks_fts_v2 (block_id, current_unicode_text, norm_text, english_text) VALUES (?1, ?2, ?3, ?4)",
                    params![bid, uni, norm, en],
                )?;
            }
        }
        Ok(())
    }

    pub fn load_llm_config(&self) -> Result<LlmConfig> {
        let mut cfg = LlmConfig::from_env();
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (k, v) = row?;
            match k.as_str() {
                "api_format" | "llm_provider" => cfg.api_format = ApiFormat::from_str_lossy(&v),
                "openai_base_url" => cfg.base_url = v,
                "openai_api_key" => cfg.api_key = v,
                "vision_model" => cfg.vision_model = v,
                "text_model" => cfg.text_model = v,
                _ => {}
            }
        }
        Ok(cfg)
    }

    pub fn update_llm_settings(&self, req: &UpdateSettingsRequest) -> Result<LlmConfig> {
        {
            let conn = self.conn.lock().unwrap();
            let fmt_str = req.api_format.map(|f| f.as_str());
            let pairs = [
                ("api_format", fmt_str),
                ("openai_base_url", req.openai_base_url.as_deref()),
                ("openai_api_key", req.openai_api_key.as_deref()),
                ("vision_model", req.vision_model.as_deref()),
                ("text_model", req.text_model.as_deref()),
            ];
            for (k, val) in pairs {
                if let Some(v) = val {
                    conn.execute(
                        "INSERT INTO settings (key, value) VALUES (?1, ?2)
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        params![k, v],
                    )?;
                }
            }
        }
        self.load_llm_config()
    }

    /// Return verified font fingerprint overrides learned from crowd/user edits.
    pub fn load_verified_fingerprints(&self) -> Result<HashMap<String, LegacyFont>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT b.font_fingerprint, r.font_override
             FROM revisions r
             JOIN blocks b ON b.id = r.block_id
             WHERE b.verification_state = 'verified_gold'
               AND b.font_fingerprint != ''
               AND r.font_override IS NOT NULL",
        )?;
        let mut map = HashMap::new();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (fp, label) = row?;
            if let Some(font) = LegacyFont::from_label(&label) {
                map.insert(fp, font);
            }
        }
        Ok(map)
    }

    pub fn insert_extracted_document(
        &self,
        filename: &str,
        sha256: &str,
        domain_tag: DomainTag,
        is_gold_honeypot_doc: bool,
        pdf_path: &str,
        extracted: &ExtractedDocument,
    ) -> Result<DocumentSummary> {
        self.insert_extracted_document_with_source(
            filename,
            sha256,
            domain_tag,
            is_gold_honeypot_doc,
            pdf_path,
            None,
            extracted,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_extracted_document_with_source(
        &self,
        filename: &str,
        sha256: &str,
        domain_tag: DomainTag,
        is_gold_honeypot_doc: bool,
        pdf_path: &str,
        source_url: Option<&str>,
        extracted: &ExtractedDocument,
    ) -> Result<DocumentSummary> {
        let doc_id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let bs_dates_json = serde_json::to_string(&extracted.bs_dates)?;
        let clean_source = source_url.map(str::trim).filter(|s| !s.is_empty());

        {
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction()?;

            tx.execute(
                "INSERT INTO documents
                 (id, filename, sha256, domain_tag, is_gold_honeypot_doc, page_count, status, bs_dates_json, tags_json, notes, pdf_path, source_url, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'ingested', ?7, '[]', '', ?8, ?9, ?10, ?10)",
                params![
                    doc_id,
                    filename,
                    sha256,
                    domain_tag.as_str(),
                    i32::from(is_gold_honeypot_doc),
                    extracted.page_count as i64,
                    bs_dates_json,
                    pdf_path,
                    clean_source,
                    now,
                ],
            )?;

            for page in &extracted.pages {
                let page_id = Uuid::new_v4().to_string();
                let font_audit_json = serde_json::to_string(&page.font_audit)?;
                tx.execute(
                    "INSERT INTO pages (id, document_id, page_number, width_pt, height_pt, extraction_mode, font_audit_json, approved)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
                    params![
                        page_id,
                        doc_id,
                        page.page_number as i64,
                        page.width_pt as f64,
                        page.height_pt as f64,
                        page.extraction_mode,
                        font_audit_json,
                    ],
                )?;

                for blk in &page.blocks {
                    let block_id = Uuid::new_v4().to_string();
                    let bbox_json = serde_json::to_string(&blk.bbox)?;
                    let state = if is_gold_honeypot_doc {
                        VerificationState::VerifiedGold
                    } else if blk.confidence.needs_review {
                        VerificationState::NeedsArena
                    } else {
                        VerificationState::Unverified
                    };
                    let honeypot_gold = if is_gold_honeypot_doc {
                        Some(blk.transcoded_text.as_str())
                    } else {
                        None
                    };

                    let style_json = serde_json::to_string(&blk.style)?;

                    tx.execute(
                        "INSERT INTO blocks
                         (id, page_id, block_order, bbox_json, raw_text, font_name, font_fingerprint,
                          transcoded_text, vision_ocr_text, current_unicode_text, english_text,
                          confidence_score, verification_state, is_honeypot, honeypot_gold_text, style_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?8, NULL, ?9, ?10, ?11, ?12, ?13)",
                        params![
                            block_id,
                            page_id,
                            blk.block_order as i64,
                            bbox_json,
                            blk.raw_text,
                            blk.font_name,
                            blk.font_fingerprint,
                            blk.transcoded_text,
                            blk.confidence.score,
                            state.as_str(),
                            i32::from(is_gold_honeypot_doc),
                            honeypot_gold,
                            style_json,
                        ],
                    )?;

                    let norm = normalize_search_text(&blk.transcoded_text);
                    tx.execute(
                        "INSERT INTO blocks_fts_v2 (block_id, current_unicode_text, norm_text, english_text)
                         VALUES (?1, ?2, ?3, '')",
                        params![block_id, blk.transcoded_text, norm],
                    )?;
                }
            }

            tx.commit()?;
        }

        self.get_document_summary(&doc_id)?
            .ok_or_else(|| anyhow!("newly inserted document missing"))
    }

    /// Mark an existing block as a gold honey-pot block (used for Constitution of Nepal 2072 clauses & tests).
    pub fn set_block_honeypot(&self, block_id: &str, gold_text: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE blocks
             SET is_honeypot = 1, honeypot_gold_text = ?2, current_unicode_text = ?2, verification_state = 'verified_gold'
             WHERE id = ?1",
            params![block_id, gold_text],
        )?;
        sync_fts(&conn, block_id, gold_text, None)?;
        Ok(())
    }

    pub fn set_block_vision_ocr(&self, block_id: &str, vision_text: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE blocks
             SET vision_ocr_text = ?2,
                 verification_state = CASE
                     WHEN verification_state = 'unverified' AND transcoded_text != ?2 THEN 'needs_arena'
                     ELSE verification_state
                 END
             WHERE id = ?1",
            params![block_id, vision_text],
        )?;
        Ok(())
    }

    pub fn list_documents(&self, domain_filter: Option<&str>) -> Result<Vec<DocumentSummary>> {
        let conn = self.conn.lock().unwrap();
        let sql = if domain_filter.is_some() {
            "SELECT
                 d.id, d.filename, d.sha256, d.domain_tag, d.is_gold_honeypot_doc, d.page_count,
                 d.status, d.bs_dates_json, d.tags_json, d.notes, d.created_at, d.updated_at,
                 COUNT(b.id) AS total_blocks,
                 COALESCE(SUM(CASE WHEN b.verification_state = 'verified_gold' THEN 1 ELSE 0 END), 0) AS verified_blocks,
                 json_group_array(DISTINCT b.font_name) AS fonts_json,
                 (SELECT json_group_array(p2.font_audit_json) FROM pages p2 WHERE p2.document_id = d.id) AS page_audits_json,
                 d.source_url, d.pdf_path
             FROM documents d
             LEFT JOIN pages p ON p.document_id = d.id
             LEFT JOIN blocks b ON b.page_id = p.id
             WHERE d.domain_tag = ?1
             GROUP BY d.id
             ORDER BY d.created_at DESC"
        } else {
            "SELECT
                 d.id, d.filename, d.sha256, d.domain_tag, d.is_gold_honeypot_doc, d.page_count,
                 d.status, d.bs_dates_json, d.tags_json, d.notes, d.created_at, d.updated_at,
                 COUNT(b.id) AS total_blocks,
                 COALESCE(SUM(CASE WHEN b.verification_state = 'verified_gold' THEN 1 ELSE 0 END), 0) AS verified_blocks,
                 json_group_array(DISTINCT b.font_name) AS fonts_json,
                 (SELECT json_group_array(p2.font_audit_json) FROM pages p2 WHERE p2.document_id = d.id) AS page_audits_json,
                 d.source_url, d.pdf_path
             FROM documents d
             LEFT JOIN pages p ON p.document_id = d.id
             LEFT JOIN blocks b ON b.page_id = p.id
             GROUP BY d.id
             ORDER BY d.created_at DESC"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = if let Some(d) = domain_filter {
            stmt.query_map(params![d], row_to_document_summary)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            stmt.query_map([], row_to_document_summary)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(rows)
    }

    pub fn find_document_by_sha256(&self, sha256: &str) -> Result<Option<DocumentSummary>> {
        let trimmed = sha256.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let conn = self.conn.lock().unwrap();
        let doc_id: Option<String> = conn
            .query_row(
                "SELECT id FROM documents WHERE sha256 = ?1 ORDER BY created_at DESC LIMIT 1",
                params![trimmed],
                |r| r.get(0),
            )
            .optional()?;
        match doc_id {
            Some(id) => get_document_summary_conn(&conn, &id),
            None => Ok(None),
        }
    }

    pub fn find_document_by_source_url(&self, source_url: &str) -> Result<Option<DocumentSummary>> {
        let trimmed = source_url.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let conn = self.conn.lock().unwrap();
        let doc_id: Option<String> = conn
            .query_row(
                "SELECT id FROM documents WHERE source_url = ?1 ORDER BY created_at DESC LIMIT 1",
                params![trimmed],
                |r| r.get(0),
            )
            .optional()?;
        match doc_id {
            Some(id) => get_document_summary_conn(&conn, &id),
            None => Ok(None),
        }
    }

    pub fn attach_pdf_to_document(
        &self,
        doc_id: &str,
        pdf_path: &str,
        sha256: &str,
        source_url: Option<&str>,
    ) -> Result<Option<DocumentSummary>> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        let clean_source = source_url.map(str::trim).filter(|s| !s.is_empty());
        let updated = conn.execute(
            "UPDATE documents
             SET pdf_path = ?2,
                 sha256 = CASE WHEN TRIM(sha256) = '' THEN ?3 ELSE sha256 END,
                 source_url = COALESCE(?4, source_url),
                 updated_at = ?5
             WHERE id = ?1",
            params![doc_id, pdf_path, sha256, clean_source, now],
        )?;
        if updated == 0 {
            return Ok(None);
        }
        get_document_summary_conn(&conn, doc_id)
    }

    pub fn set_document_source_url(
        &self,
        doc_id: &str,
        source_url: Option<&str>,
    ) -> Result<Option<DocumentSummary>> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        let clean_source = source_url.map(str::trim).filter(|s| !s.is_empty());
        conn.execute(
            "UPDATE documents SET source_url = ?2, updated_at = ?3 WHERE id = ?1",
            params![doc_id, clean_source, now],
        )?;
        get_document_summary_conn(&conn, doc_id)
    }

    pub fn export_portable_state(&self, doc_id: &str) -> Result<Option<PortableDocumentState>> {
        let Some(detail) = self.get_document_detail(doc_id)? else {
            return Ok(None);
        };
        Ok(Some(PortableDocumentState::from_detail(
            &detail,
            Utc::now().to_rfc3339(),
        )))
    }

    /// Import a `.akshar.json` `PortableDocumentState`.
    ///
    /// - If `target_doc_id` is supplied, OR a local document with the same non-empty `sha256`
    ///   already exists, overlays all block edits, styles, English text, verification states,
    ///   page approvals, notes, tags, status, and source URL onto that existing document while
    ///   recording undoable revisions and preserving its PDF binary.
    /// - Otherwise creates a new state-only editable document (`pdf_path = ""`, `has_pdf = false`)
    ///   populated with every page and block from the JSON so the user can edit immediately and
    ///   attach the matching PDF later.
    pub fn import_portable_state(
        &self,
        state: &PortableDocumentState,
        target_doc_id: Option<&str>,
    ) -> Result<DocumentSummary> {
        if state.schema_version == 0 || state.schema_version > PORTABLE_STATE_SCHEMA_VERSION {
            return Err(anyhow!(
                "Unsupported portable state schema_version {} (supported: 1..={})",
                state.schema_version,
                PORTABLE_STATE_SCHEMA_VERSION
            ));
        }

        let now = Utc::now().to_rfc3339();
        let mut conn = self.conn.lock().unwrap();

        let existing_doc_id: Option<String> = if let Some(tid) = target_doc_id.filter(|s| !s.trim().is_empty()) {
            let exists: Option<String> = conn
                .query_row("SELECT id FROM documents WHERE id = ?1", params![tid], |r| r.get(0))
                .optional()?;
            if exists.is_none() {
                return Err(anyhow!("Target document `{tid}` not found"));
            }
            exists
        } else if !state.sha256.trim().is_empty() {
            conn.query_row(
                "SELECT id FROM documents WHERE sha256 = ?1 ORDER BY created_at DESC LIMIT 1",
                params![state.sha256.trim()],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };

        let tx = conn.transaction()?;

        let final_doc_id = if let Some(doc_id) = existing_doc_id {
            // Overlay onto existing document (preserving pdf_path & recording undoable revisions)
            let tags_json = serde_json::to_string(&state.tags)?;
            let clean_source = state
                .source_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let status = if state.status.trim().is_empty() {
                "ingested"
            } else {
                state.status.trim()
            };
            let domain = DomainTag::from_str_lossy(&state.domain_tag);

            tx.execute(
                "UPDATE documents
                 SET status = ?2,
                     domain_tag = ?3,
                     tags_json = ?4,
                     notes = ?5,
                     source_url = COALESCE(?6, source_url),
                     updated_at = ?7
                 WHERE id = ?1",
                params![
                    doc_id,
                    status,
                    domain.as_str(),
                    tags_json,
                    state.notes,
                    clean_source,
                    now,
                ],
            )?;

            for p_state in &state.pages {
                let page_id: Option<String> = tx
                    .query_row(
                        "SELECT id FROM pages WHERE document_id = ?1 AND page_number = ?2",
                        params![doc_id, p_state.page_number as i64],
                        |r| r.get(0),
                    )
                    .optional()?;
                let Some(page_id) = page_id else {
                    continue;
                };
                tx.execute(
                    "UPDATE pages SET approved = ?2 WHERE id = ?1",
                    params![page_id, i32::from(p_state.approved)],
                )?;

                for b_state in &p_state.blocks {
                    let existing_blk: Option<(String, String)> = tx
                        .query_row(
                            "SELECT id, current_unicode_text FROM blocks WHERE page_id = ?1 AND block_order = ?2",
                            params![page_id, b_state.block_order as i64],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let Some((block_id, prev_text)) = existing_blk else {
                        continue;
                    };

                    if prev_text != b_state.current_unicode_text {
                        let rev_id = Uuid::new_v4().to_string();
                        tx.execute(
                            "INSERT INTO revisions (id, block_id, previous_text, new_text, font_override, reason, created_at)
                             VALUES (?1, ?2, ?3, ?4, NULL, 'import_state_json', ?5)",
                            params![
                                rev_id,
                                block_id,
                                prev_text,
                                b_state.current_unicode_text,
                                now,
                            ],
                        )?;
                    }

                    let style_json = serde_json::to_string(&b_state.style)?;
                    tx.execute(
                        "UPDATE blocks
                         SET current_unicode_text = ?2,
                             english_text = ?3,
                             style_json = ?4,
                             verification_state = ?5
                         WHERE id = ?1",
                        params![
                            block_id,
                            b_state.current_unicode_text,
                            b_state.english_text,
                            style_json,
                            b_state.verification_state.as_str(),
                        ],
                    )?;

                    sync_fts(
                        &tx,
                        &block_id,
                        &b_state.current_unicode_text,
                        b_state.english_text.as_deref(),
                    )?;
                }
            }

            // Refresh BS dates after overlaying edited text
            let mut text_stmt = tx.prepare(
                "SELECT b.current_unicode_text
                 FROM blocks b
                 JOIN pages p ON p.id = b.page_id
                 WHERE p.document_id = ?1
                 ORDER BY p.page_number ASC, b.block_order ASC",
            )?;
            let all_texts: Vec<String> = text_stmt
                .query_map(params![doc_id], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(text_stmt);
            let combined = all_texts.join("\n");
            let bs_dates_json = serde_json::to_string(&extract_bs_dates(&combined))?;
            tx.execute(
                "UPDATE documents SET bs_dates_json = ?2 WHERE id = ?1",
                params![doc_id, bs_dates_json],
            )?;

            doc_id
        } else {
            // Create a new state-only editable document (pdf_path = "" -> has_pdf = false)
            let doc_id = Uuid::new_v4().to_string();
            let filename = if state.filename.trim().is_empty() {
                "imported-state.pdf"
            } else {
                state.filename.trim()
            };
            let domain = DomainTag::from_str_lossy(&state.domain_tag);
            let status = if state.status.trim().is_empty() {
                "ingested"
            } else {
                state.status.trim()
            };
            let tags_json = serde_json::to_string(&state.tags)?;
            let clean_source = state
                .source_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let mut all_text = String::new();
            for p in &state.pages {
                for b in &p.blocks {
                    all_text.push_str(&b.current_unicode_text);
                    all_text.push('\n');
                }
            }
            let bs_dates_json = serde_json::to_string(&extract_bs_dates(&all_text))?;

            tx.execute(
                "INSERT INTO documents
                 (id, filename, sha256, domain_tag, is_gold_honeypot_doc, page_count, status, bs_dates_json, tags_json, notes, pdf_path, source_url, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, ?7, ?8, ?9, '', ?10, ?11, ?11)",
                params![
                    doc_id,
                    filename,
                    state.sha256.trim(),
                    domain.as_str(),
                    state.pages.len() as i64,
                    status,
                    bs_dates_json,
                    tags_json,
                    state.notes,
                    clean_source,
                    now,
                ],
            )?;

            for p_state in &state.pages {
                let page_id = Uuid::new_v4().to_string();
                let font_audit_json = serde_json::to_string(&p_state.font_audit)?;
                let mode = if p_state.extraction_mode.trim().is_empty() {
                    "portable_state_json"
                } else {
                    p_state.extraction_mode.trim()
                };
                tx.execute(
                    "INSERT INTO pages (id, document_id, page_number, width_pt, height_pt, extraction_mode, font_audit_json, approved)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        page_id,
                        doc_id,
                        p_state.page_number as i64,
                        p_state.width_pt as f64,
                        p_state.height_pt as f64,
                        mode,
                        font_audit_json,
                        i32::from(p_state.approved),
                    ],
                )?;

                for b_state in &p_state.blocks {
                    let block_id = Uuid::new_v4().to_string();
                    let bbox_json = serde_json::to_string(&b_state.bbox)?;
                    let style_json = serde_json::to_string(&b_state.style)?;
                    let transcoded = if b_state.transcoded_text.is_empty() {
                        &b_state.current_unicode_text
                    } else {
                        &b_state.transcoded_text
                    };
                    tx.execute(
                        "INSERT INTO blocks
                         (id, page_id, block_order, bbox_json, raw_text, font_name, font_fingerprint,
                          transcoded_text, vision_ocr_text, current_unicode_text, english_text,
                          confidence_score, verification_state, is_honeypot, honeypot_gold_text, style_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?10, ?11, ?12, 0, NULL, ?13)",
                        params![
                            block_id,
                            page_id,
                            b_state.block_order as i64,
                            bbox_json,
                            b_state.raw_text,
                            b_state.font_name,
                            b_state.font_fingerprint,
                            transcoded,
                            b_state.current_unicode_text,
                            b_state.english_text,
                            b_state.confidence,
                            b_state.verification_state.as_str(),
                            style_json,
                        ],
                    )?;

                    sync_fts(
                        &tx,
                        &block_id,
                        &b_state.current_unicode_text,
                        b_state.english_text.as_deref(),
                    )?;
                }
            }

            doc_id
        };

        tx.commit()?;
        get_document_summary_conn(&conn, &final_doc_id)?
            .ok_or_else(|| anyhow!("imported document missing after commit"))
    }

    pub fn get_document_summary(&self, doc_id: &str) -> Result<Option<DocumentSummary>> {
        let conn = self.conn.lock().unwrap();
        get_document_summary_conn(&conn, doc_id)
    }

    pub fn get_document_pdf_path(&self, doc_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT pdf_path FROM documents WHERE id = ?1",
            params![doc_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_document_detail(&self, doc_id: &str) -> Result<Option<DocumentDetail>> {
        let conn = self.conn.lock().unwrap();
        let Some(document) = get_document_summary_conn(&conn, doc_id)? else {
            return Ok(None);
        };

        let mut stmt = conn.prepare(
            "SELECT
                 p.id, p.document_id, p.page_number, p.width_pt, p.height_pt,
                 p.extraction_mode, p.font_audit_json, p.approved,
                 b.id, b.page_id, b.block_order, b.bbox_json, b.raw_text, b.font_name,
                 b.font_fingerprint, b.transcoded_text, b.vision_ocr_text,
                 b.current_unicode_text, b.english_text, b.confidence_score,
                 b.verification_state, b.is_honeypot, b.style_json
             FROM pages p
             LEFT JOIN blocks b ON b.page_id = p.id
             WHERE p.document_id = ?1
             ORDER BY p.page_number ASC, b.block_order ASC",
        )?;

        let mut pages: Vec<PageDetail> = Vec::new();
        let mut rows = stmt.query(params![doc_id])?;
        while let Some(r) = rows.next()? {
            let page_id = r.get_ref(0)?.as_str()?;
            if pages.last().is_none_or(|pd| pd.page.id != page_id) {
                let fa_json = r.get_ref(6)?.as_str()?;
                let font_audit: Vec<FontAuditEntry> =
                    serde_json::from_str(fa_json).unwrap_or_default();
                let page = PageSummary {
                    id: page_id.to_string(),
                    document_id: r.get(1)?,
                    page_number: r.get::<_, i64>(2)? as usize,
                    width_pt: r.get::<_, f64>(3)? as f32,
                    height_pt: r.get::<_, f64>(4)? as f32,
                    extraction_mode: r.get(5)?,
                    font_audit,
                    approved: r.get::<_, i64>(7)? != 0,
                };
                pages.push(PageDetail {
                    page,
                    blocks: Vec::new(),
                });
            }

            if r.get_ref(8)? != rusqlite::types::ValueRef::Null {
                let block = row_to_block_dto_offset(r, 8)?;
                pages.last_mut().unwrap().blocks.push(block);
            }
        }

        Ok(Some(DocumentDetail { document, pages }))
    }

    pub fn update_document_meta(
        &self,
        doc_id: &str,
        req: &UpdateDocumentMetaRequest,
    ) -> Result<Option<DocumentSummary>> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        if let Some(filename) = &req.filename {
            let trimmed = filename.trim();
            if !trimmed.is_empty() {
                conn.execute(
                    "UPDATE documents SET filename = ?2, updated_at = ?3 WHERE id = ?1",
                    params![doc_id, trimmed, now],
                )?;
            }
        }
        if let Some(status) = &req.status {
            conn.execute(
                "UPDATE documents SET status = ?2, updated_at = ?3 WHERE id = ?1",
                params![doc_id, status, now],
            )?;
        }
        if let Some(domain) = req.domain_tag {
            conn.execute(
                "UPDATE documents SET domain_tag = ?2, updated_at = ?3 WHERE id = ?1",
                params![doc_id, domain.as_str(), now],
            )?;
        }
        if let Some(tags) = &req.tags {
            let json = serde_json::to_string(tags)?;
            conn.execute(
                "UPDATE documents SET tags_json = ?2, updated_at = ?3 WHERE id = ?1",
                params![doc_id, json, now],
            )?;
        }
        if let Some(notes) = &req.notes {
            conn.execute(
                "UPDATE documents SET notes = ?2, updated_at = ?3 WHERE id = ?1",
                params![doc_id, notes, now],
            )?;
        }
        if let Some(source_url) = &req.source_url {
            let trimmed = source_url.trim();
            let val: Option<&str> = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
            conn.execute(
                "UPDATE documents SET source_url = ?2, updated_at = ?3 WHERE id = ?1",
                params![doc_id, val, now],
            )?;
        }
        get_document_summary_conn(&conn, doc_id)
    }

    pub fn update_page_approved(
        &self,
        doc_id: &str,
        page_number: usize,
        approved: bool,
    ) -> Result<Option<PageSummary>> {
        let conn = self.conn.lock().unwrap();
        let updated = conn.execute(
            "UPDATE pages SET approved = ?3 WHERE document_id = ?1 AND page_number = ?2",
            params![doc_id, page_number as i64, i32::from(approved)],
        )?;
        if updated == 0 {
            return Ok(None);
        }
        conn.query_row(
            "SELECT id, document_id, page_number, width_pt, height_pt, extraction_mode, font_audit_json, approved
             FROM pages WHERE document_id = ?1 AND page_number = ?2",
            params![doc_id, page_number as i64],
            |r| {
                let fa_json: String = r.get(6)?;
                let font_audit: Vec<FontAuditEntry> =
                    serde_json::from_str(&fa_json).unwrap_or_default();
                Ok(PageSummary {
                    id: r.get(0)?,
                    document_id: r.get(1)?,
                    page_number: r.get::<_, i64>(2)? as usize,
                    width_pt: r.get::<_, f64>(3)? as f32,
                    height_pt: r.get::<_, f64>(4)? as f32,
                    extraction_mode: r.get(5)?,
                    font_audit,
                    approved: r.get::<_, i64>(7)? != 0,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_block(&self, block_id: &str) -> Result<Option<BlockDto>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, page_id, block_order, bbox_json, raw_text, font_name, font_fingerprint,
                    transcoded_text, vision_ocr_text, current_unicode_text, english_text,
                    confidence_score, verification_state, is_honeypot, style_json
             FROM blocks WHERE id = ?1",
            params![block_id],
            row_to_block_dto,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_block_crop_context(&self, block_id: &str) -> Result<Option<(String, usize, BBox)>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT d.pdf_path, p.page_number, b.bbox_json
             FROM blocks b
             JOIN pages p ON p.id = b.page_id
             JOIN documents d ON d.id = p.document_id
             WHERE b.id = ?1",
            params![block_id],
            |r| {
                let pdf_path: String = r.get(0)?;
                let page_number = r.get::<_, i64>(1)? as usize;
                let bbox_json: String = r.get(2)?;
                let bbox: BBox = serde_json::from_str(&bbox_json)
                    .unwrap_or(BBox::clamped(0.0, 0.0, 1.0, 1.0));
                Ok((pdf_path, page_number, bbox))
            },
        )
        .optional()
        .map_err(Into::into)
    }

    fn update_block_in_tx(
        tx: &rusqlite::Transaction<'_>,
        block_id: &str,
        req: &UpdateBlockRequest,
    ) -> Result<Option<BlockDto>> {
        let existing: Option<(String, Option<String>, String)> = tx
            .query_row(
                "SELECT current_unicode_text, english_text, verification_state FROM blocks WHERE id = ?1",
                params![block_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((prev_text, prev_en, prev_state)) = existing else {
            return Ok(None);
        };

        let new_en = req.english_text.clone().or(prev_en);
        let new_state = match req.resolved_verification_action() {
            akshar_types::VerificationAction::MarkVerified => {
                VerificationState::VerifiedGold.as_str().to_string()
            }
            akshar_types::VerificationAction::DemoteToUnverified => {
                VerificationState::Unverified.as_str().to_string()
            }
            akshar_types::VerificationAction::Preserve => prev_state,
        };

        let rev_id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "INSERT INTO revisions (id, block_id, previous_text, new_text, font_override, reason, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                rev_id,
                block_id,
                prev_text,
                req.current_unicode_text,
                req.font_override,
                req.reason.as_deref().unwrap_or("workbench_edit"),
                now,
            ],
        )?;

        if let Some(ref font_ov) = req.font_override
            && !font_ov.trim().is_empty()
        {
            tx.execute(
                "UPDATE blocks
                 SET current_unicode_text = ?2, english_text = ?3, verification_state = ?4, font_name = ?5
                 WHERE id = ?1",
                params![
                    block_id,
                    req.current_unicode_text,
                    new_en,
                    new_state,
                    font_ov.trim()
                ],
            )?;
        } else {
            tx.execute(
                "UPDATE blocks
                 SET current_unicode_text = ?2, english_text = ?3, verification_state = ?4
                 WHERE id = ?1",
                params![block_id, req.current_unicode_text, new_en, new_state],
            )?;
        }

        if let Some(ref style) = req.style {
            let style_json = serde_json::to_string(style)?;
            tx.execute(
                "UPDATE blocks SET style_json = ?2 WHERE id = ?1",
                params![block_id, style_json],
            )?;
        }

        sync_fts(tx, block_id, &req.current_unicode_text, new_en.as_deref())?;

        tx.query_row(
            "SELECT id, page_id, block_order, bbox_json, raw_text, font_name, font_fingerprint,
                    transcoded_text, vision_ocr_text, current_unicode_text, english_text,
                    confidence_score, verification_state, is_honeypot, style_json
             FROM blocks WHERE id = ?1",
            params![block_id],
            row_to_block_dto,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn update_block(
        &self,
        block_id: &str,
        req: &UpdateBlockRequest,
    ) -> Result<Option<BlockDto>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let out = Self::update_block_in_tx(&tx, block_id, req)?;
        tx.commit()?;
        Ok(out)
    }

    /// Atomically update only `english_text` (and FTS index using the latest stored Nepali text),
    /// preventing async translation calls from overwriting concurrent Nepali edits.
    pub fn set_block_english_text(
        &self,
        block_id: &str,
        english_text: &str,
    ) -> Result<Option<BlockDto>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT current_unicode_text FROM blocks WHERE id = ?1",
                params![block_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current_unicode) = existing else {
            return Ok(None);
        };
        tx.execute(
            "UPDATE blocks SET english_text = ?2 WHERE id = ?1",
            params![block_id, english_text],
        )?;
        sync_fts(&tx, block_id, &current_unicode, Some(english_text))?;
        let dto = tx
            .query_row(
                "SELECT id, page_id, block_order, bbox_json, raw_text, font_name, font_fingerprint,
                        transcoded_text, vision_ocr_text, current_unicode_text, english_text,
                        confidence_score, verification_state, is_honeypot, style_json
                 FROM blocks WHERE id = ?1",
                params![block_id],
                row_to_block_dto,
            )
            .optional()?;
        tx.commit()?;
        Ok(dto)
    }

    pub fn list_revisions(&self, block_id: &str) -> Result<Vec<RevisionDto>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, block_id, previous_text, new_text, font_override, reason, created_at
             FROM revisions WHERE block_id = ?1 ORDER BY created_at DESC",
        )?;
        let rows = stmt
            .query_map(params![block_id], |r| {
                Ok(RevisionDto {
                    id: r.get(0)?,
                    block_id: r.get(1)?,
                    previous_text: r.get(2)?,
                    new_text: r.get(3)?,
                    font_override: r.get(4)?,
                    reason: r.get(5)?,
                    created_at: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn rollback_revision(&self, block_id: &str, rev_id: &str) -> Result<Option<BlockDto>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let target_text: Option<String> = tx
            .query_row(
                "SELECT previous_text FROM revisions WHERE id = ?1 AND block_id = ?2",
                params![rev_id, block_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(prev) = target_text else {
            return Ok(None);
        };
        let out = Self::update_block_in_tx(
            &tx,
            block_id,
            &UpdateBlockRequest {
                current_unicode_text: prev,
                english_text: None,
                font_override: None,
                reason: Some(format!("rollback:{rev_id}")),
                mark_verified: None,
                verification_action: Some(akshar_types::VerificationAction::DemoteToUnverified),
                style: None,
            },
        )?;
        tx.commit()?;
        Ok(out)
    }

    pub fn search_blocks(
        &self,
        query: &str,
        limit: usize,
        opts: SearchOptions,
    ) -> Result<Vec<SearchHitDto>> {
        let Some(compiled) = CompiledSearchQuery::compile(query, opts)
            .map_err(|msg| anyhow!("invalid search query: {msg}"))?
        else {
            return Ok(Vec::new());
        };
        self.search_blocks_compiled(query, &compiled, opts, limit)
    }

    pub fn search_blocks_compiled(
        &self,
        query: &str,
        compiled: &CompiledSearchQuery,
        opts: SearchOptions,
        limit: usize,
    ) -> Result<Vec<SearchHitDto>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        // Skip FTS5 shortcut whenever regex, case-sensitivity, or whole-word semantics are requested
        // so flag behavior is 100% faithful across all blocks.
        let use_fts_shortcut = !opts.regex && !opts.case_sensitive && !opts.whole_word;
        let fts_query = if use_fts_shortcut {
            let norm_query = normalize_search_text(trimmed);
            let tokens: Vec<String> = norm_query
                .split_whitespace()
                .filter(|t| !t.is_empty())
                .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
                .collect();
            if tokens.is_empty() {
                None
            } else {
                Some(tokens.join(" AND "))
            }
        } else {
            None
        };

        struct RawSearchCandidate {
            document_id: String,
            filename: String,
            domain_tag: String,
            page_number: usize,
            block_id: String,
            snippet_nepali: String,
            snippet_english: Option<String>,
            bbox_json: String,
        }

        let (mut rows, mut seen, candidates) = {
            let conn = self.conn.lock().unwrap();
            let mut rows = Vec::new();
            if let Some(ref fts_q) = fts_query {
                let mut stmt = conn.prepare(
                    "SELECT d.id, d.filename, d.domain_tag, p.page_number, b.id, b.current_unicode_text, b.english_text, b.bbox_json
                     FROM blocks_fts_v2 f
                     JOIN blocks b ON b.id = f.block_id
                     JOIN pages p ON p.id = b.page_id
                     JOIN documents d ON d.id = p.document_id
                     WHERE blocks_fts_v2 MATCH ?1
                     ORDER BY bm25(blocks_fts_v2, 8.0, 5.0, 4.0)
                     LIMIT ?2",
                )?;
                if let Ok(mapped) = stmt.query_map(params![fts_q, (limit * 2) as i64], |r| {
                    let bbox_json: String = r.get(7)?;
                    let bbox = serde_json::from_str::<BBox>(&bbox_json).ok();
                    Ok(SearchHitDto {
                        document_id: r.get(0)?,
                        filename: r.get(1)?,
                        domain_tag: DomainTag::from_str_lossy(&r.get::<_, String>(2)?),
                        page_number: r.get::<_, i64>(3)? as usize,
                        block_id: r.get(4)?,
                        snippet_nepali: r.get(5)?,
                        snippet_english: r.get(6)?,
                        bbox,
                    })
                }) {
                    for hit in mapped.flatten() {
                        if compiled
                            .match_block(&hit.snippet_nepali, hit.snippet_english.as_deref())
                            .is_some()
                        {
                            rows.push(hit);
                            if rows.len() >= limit {
                                break;
                            }
                        }
                    }
                }
            }

            if rows.len() >= limit {
                return Ok(rows);
            }

            // Read raw candidate rows and release Mutex<Connection> BEFORE scoring
            // and deferred bbox_json parsing!
            let seen: HashSet<String> = rows.iter().map(|h| h.block_id.clone()).collect();
            let mut stmt2 = conn.prepare(
                "SELECT d.id, d.filename, d.domain_tag, p.page_number, b.id, b.current_unicode_text, b.english_text, b.bbox_json
                 FROM blocks b
                 JOIN pages p ON p.id = b.page_id
                 JOIN documents d ON d.id = p.document_id
                 LIMIT 8000",
            )?;
            let mut candidates = Vec::new();
            let mut cand_rows = stmt2.query([])?;
            while let Some(r) = cand_rows.next()? {
                let block_id = r.get_ref(4)?.as_str()?;
                if seen.contains(block_id) {
                    continue;
                }
                candidates.push(RawSearchCandidate {
                    document_id: r.get(0)?,
                    filename: r.get(1)?,
                    domain_tag: r.get(2)?,
                    page_number: r.get::<_, i64>(3)? as usize,
                    block_id: block_id.to_string(),
                    snippet_nepali: r.get(5)?,
                    snippet_english: r.get(6)?,
                    bbox_json: r.get(7)?,
                });
            }
            (rows, seen, candidates)
        };

        let mut scored: Vec<(f32, RawSearchCandidate)> = Vec::new();
        for cand in candidates {
            if seen.contains(&cand.block_id) {
                continue;
            }
            if let Some(m) =
                compiled.match_block(&cand.snippet_nepali, cand.snippet_english.as_deref())
            {
                seen.insert(cand.block_id.clone());
                scored.push((m.score, cand));
            }
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        let remaining = limit.saturating_sub(rows.len());
        rows.extend(scored.into_iter().take(remaining).map(|(_, cand)| {
            let bbox = serde_json::from_str::<BBox>(&cand.bbox_json).ok();
            SearchHitDto {
                document_id: cand.document_id,
                filename: cand.filename,
                domain_tag: DomainTag::from_str_lossy(&cand.domain_tag),
                page_number: cand.page_number,
                block_id: cand.block_id,
                snippet_nepali: cand.snippet_nepali,
                snippet_english: cand.snippet_english,
                bbox,
            }
        }));
        Ok(rows)
    }

    /// Select the next prioritized Arena verification card for `session_token`.
    /// Interleaves 5% gold-standard honey-pot clauses (~1 in 20 votes) to score session trust.
    pub fn next_arena_task(&self, session_token: &str) -> Result<Option<ArenaTaskDto>> {
        let session_hash = hash_session_token(session_token);
        let conn = self.conn.lock().unwrap();

        let total_votes: i64 = conn
            .query_row(
                "SELECT total_votes FROM annotator_sessions WHERE session_hash = ?1",
                params![session_hash],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);

        // Interleave a honey-pot clause ~5% of the time (every 20th task after vote #1)
        let serve_honeypot = total_votes > 0 && total_votes % 20 == 0;
        if serve_honeypot
            && let Some(task) = query_next_arena_block(&conn, &session_hash, true)?
        {
            return Ok(Some(task));
        }

        if let Some(task) = query_next_arena_block(&conn, &session_hash, false)? {
            return Ok(Some(task));
        }

        // Fallback to any unseen honey-pot if queue is otherwise empty
        query_next_arena_block(&conn, &session_hash, true)
    }

    /// Record a crowd vote atomically inside a `BEGIN IMMEDIATE` SQLite transaction,
    /// enforce `UNIQUE(block_id, session_hash)` and immutable `verified_gold`, update anonymous
    /// honey-pot trust score, and promote block to `verified_gold` once `K = 2` trusted sessions
    /// agree on the exact UTF-8 string.
    pub fn record_arena_vote(&self, req: &ArenaVoteRequest) -> Result<ArenaVoteResponse> {
        let session_hash = hash_session_token(&req.session_token);
        let now = Utc::now().to_rfc3339();
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Ensure annotator session exists
        tx.execute(
            "INSERT OR IGNORE INTO annotator_sessions
             (session_hash, honeypots_seen, honeypots_passed, trust_score, total_votes, last_active_at)
             VALUES (?1, 0, 0, ?2, 0, ?3)",
            params![session_hash, DEFAULT_TRUST_SCORE, now],
        )?;

        let (is_honeypot, honeypot_gold, current_text, cur_state): (
            i64,
            Option<String>,
            String,
            String,
        ) = tx
            .query_row(
                "SELECT is_honeypot, honeypot_gold_text, current_unicode_text, verification_state
                 FROM blocks WHERE id = ?1",
                params![req.block_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .with_context(|| format!("block {} not found", req.block_id))?;

        let cur_consensus = ConsensusState::from_str_lossy(&cur_state);
        if is_honeypot == 0 && cur_consensus.is_immutable() {
            return Err(anyhow!(FeedbackError::ImmutableVerifiedGold {
                block_id: req.block_id.clone(),
            }));
        }

        let (mut hp_seen, mut hp_passed, mut trust_score, total_votes): (i64, i64, f64, i64) = tx
            .query_row(
                "SELECT honeypots_seen, honeypots_passed, trust_score, total_votes
                 FROM annotator_sessions WHERE session_hash = ?1",
                params![session_hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;

        let proposed_trimmed = req.proposed_text.trim().to_string();
        let tags_json = serde_json::to_string(&req.failure_tags)?;
        let vote_id = Uuid::new_v4().to_string();

        if let Err(err) = tx.execute(
            "INSERT INTO crowd_votes
             (id, block_id, session_hash, candidate_chosen, proposed_text, font_override, failure_tags_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                vote_id,
                req.block_id,
                session_hash,
                req.candidate_chosen.as_str(),
                proposed_trimmed,
                req.font_override,
                tags_json,
                now,
            ],
        ) {
            if matches!(
                err,
                rusqlite::Error::SqliteFailure(sqlite_err, _)
                    if sqlite_err.code == ErrorCode::ConstraintViolation
            ) {
                return Err(anyhow!(FeedbackError::DuplicateVote {
                    block_id: req.block_id.clone(),
                    session_hash,
                }));
            }
            return Err(err.into());
        }

        if is_honeypot != 0 {
            hp_seen += 1;
            let expected = honeypot_gold.as_deref().unwrap_or(&current_text).trim();
            let passed = proposed_trimmed == expected;
            if passed {
                hp_passed += 1;
            }
            trust_score = update_annotator_trust(trust_score, passed);

            tx.execute(
                "UPDATE annotator_sessions
                 SET honeypots_seen = ?2, honeypots_passed = ?3, trust_score = ?4, total_votes = ?5, last_active_at = ?6
                 WHERE session_hash = ?1",
                params![
                    session_hash,
                    hp_seen,
                    hp_passed,
                    trust_score,
                    total_votes + 1,
                    now
                ],
            )?;

            tx.commit()?;
            return Ok(ArenaVoteResponse {
                accepted: true,
                promoted_to_gold: false,
                new_verification_state: VerificationState::from_str_lossy(&cur_state),
                session_trust_score: trust_score as f32,
                agreement_count: 0,
            });
        }

        // Update vote count for non-honeypot vote
        tx.execute(
            "UPDATE annotator_sessions
             SET total_votes = ?2, last_active_at = ?3
             WHERE session_hash = ?1",
            params![session_hash, total_votes + 1, now],
        )?;

        // Count distinct trusted sessions (trust_score >= TRUST_GATE_THRESHOLD) agreeing on exact proposed_text
        let agreement_count: i64 = tx.query_row(
            "SELECT COUNT(DISTINCT v.session_hash)
             FROM crowd_votes v
             JOIN annotator_sessions s ON s.session_hash = v.session_hash
             WHERE v.block_id = ?1
               AND v.proposed_text = ?2
               AND s.trust_score >= ?3",
            params![req.block_id, proposed_trimmed, TRUST_GATE_THRESHOLD],
            |r| r.get(0),
        )?;

        let mut promoted = false;
        let new_state = if agreement_count as usize >= CONSENSUS_K {
            let staged = if matches!(
                cur_consensus,
                ConsensusState::Unverified | ConsensusState::NeedsReview
            ) {
                if !cur_consensus.can_transition_to(ConsensusState::ConsensusPending) {
                    return Err(anyhow!(FeedbackError::InvalidTransition {
                        from: cur_consensus,
                        to: ConsensusState::ConsensusPending,
                    }));
                }
                ConsensusState::ConsensusPending
            } else {
                cur_consensus
            };
            if !staged.can_transition_to(ConsensusState::VerifiedGold) {
                return Err(anyhow!(FeedbackError::InvalidTransition {
                    from: staged,
                    to: ConsensusState::VerifiedGold,
                }));
            }
            promoted = true;
            let rev_id = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO revisions (id, block_id, previous_text, new_text, font_override, reason, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'arena_consensus_k2', ?6)",
                params![
                    rev_id,
                    req.block_id,
                    current_text,
                    proposed_trimmed,
                    req.font_override,
                    now,
                ],
            )?;

            let existing_en: Option<String> = tx.query_row(
                "SELECT english_text FROM blocks WHERE id = ?1",
                params![req.block_id],
                |r| r.get(0),
            )?;

            tx.execute(
                "UPDATE blocks
                 SET current_unicode_text = ?2, verification_state = 'verified_gold', confidence_score = 1.0
                 WHERE id = ?1",
                params![req.block_id, proposed_trimmed],
            )?;
            sync_fts(&tx, &req.block_id, &proposed_trimmed, existing_en.as_deref())?;
            VerificationState::VerifiedGold
        } else {
            if !cur_consensus.can_transition_to(ConsensusState::ConsensusPending) {
                return Err(anyhow!(FeedbackError::InvalidTransition {
                    from: cur_consensus,
                    to: ConsensusState::ConsensusPending,
                }));
            }
            tx.execute(
                "UPDATE blocks SET verification_state = 'proposed' WHERE id = ?1",
                params![req.block_id],
            )?;
            VerificationState::Proposed
        };

        tx.commit()?;

        Ok(ArenaVoteResponse {
            accepted: true,
            promoted_to_gold: promoted,
            new_verification_state: new_state,
            session_trust_score: trust_score as f32,
            agreement_count: agreement_count as usize,
        })
    }

    pub fn arena_stats(&self) -> Result<ArenaStatsDto> {
        let conn = self.conn.lock().unwrap();
        let total_blocks: i64 =
            conn.query_row("SELECT COUNT(*) FROM blocks WHERE is_honeypot = 0", [], |r| r.get(0))?;
        let needs_arena: i64 = conn.query_row(
            "SELECT COUNT(*) FROM blocks WHERE is_honeypot = 0 AND verification_state IN ('needs_arena', 'unverified')",
            [],
            |r| r.get(0),
        )?;
        let proposed: i64 = conn.query_row(
            "SELECT COUNT(*) FROM blocks WHERE is_honeypot = 0 AND verification_state = 'proposed'",
            [],
            |r| r.get(0),
        )?;
        let verified_gold: i64 = conn.query_row(
            "SELECT COUNT(*) FROM blocks WHERE is_honeypot = 0 AND verification_state = 'verified_gold'",
            [],
            |r| r.get(0),
        )?;
        let total_votes: i64 =
            conn.query_row("SELECT COUNT(*) FROM crowd_votes", [], |r| r.get(0))?;
        let active_sessions: i64 =
            conn.query_row("SELECT COUNT(*) FROM annotator_sessions", [], |r| r.get(0))?;

        Ok(ArenaStatsDto {
            total_blocks: total_blocks as usize,
            needs_arena: needs_arena as usize,
            proposed: proposed as usize,
            verified_gold: verified_gold as usize,
            total_votes: total_votes as usize,
            active_sessions: active_sessions as usize,
        })
    }

    /// Collect all `verified_gold` blocks along with their aggregated failure tags, font overrides,
    /// and trusted annotator agreement counts for `akshar export-feedback`.
    pub fn collect_verified_gold_feedback(&self) -> Result<Vec<ExportFeedbackRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT b.id, d.id, d.pdf_path, p.page_number, d.domain_tag, b.bbox_json,
                    b.raw_text, b.font_name, b.font_fingerprint, b.transcoded_text,
                    b.vision_ocr_text, b.current_unicode_text
             FROM blocks b
             JOIN pages p ON p.id = b.page_id
             JOIN documents d ON d.id = p.document_id
             WHERE b.verification_state = 'verified_gold' AND b.is_honeypot = 0
             ORDER BY d.created_at ASC, p.page_number ASC, b.block_order ASC",
        )?;

        let base_rows: Vec<_> = stmt
            .query_map([], |r| {
                let bbox_json: String = r.get(5)?;
                let bbox: BBox = serde_json::from_str(&bbox_json)
                    .unwrap_or(BBox::clamped(0.0, 0.0, 1.0, 1.0));
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)? as usize,
                    DomainTag::from_str_lossy(&r.get::<_, String>(4)?),
                    bbox,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, Option<String>>(10)?,
                    r.get::<_, String>(11)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut results = Vec::with_capacity(base_rows.len());
        for (
            block_id,
            document_id,
            pdf_path,
            page_number,
            domain_tag,
            bbox,
            raw_text,
            font_name,
            font_fingerprint,
            transcoded_text,
            vision_ocr_text,
            current_unicode_text,
        ) in base_rows
        {
            // Aggregate failure tags and font_override from crowd_votes & revisions
            let mut tags_set: HashSet<FailureTag> = HashSet::new();
            let mut font_override: Option<String> = None;

            let mut vstmt = conn.prepare(
                "SELECT failure_tags_json, font_override FROM crowd_votes WHERE block_id = ?1",
            )?;
            let vrows = vstmt.query_map(params![block_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?;
            for vr in vrows {
                let (tjson, fo) = vr?;
                if let Ok(tags) = serde_json::from_str::<Vec<FailureTag>>(&tjson) {
                    tags_set.extend(tags);
                }
                if fo.is_some() {
                    font_override = fo;
                }
            }

            if font_override.is_none() {
                font_override = conn
                    .query_row(
                        "SELECT font_override FROM revisions
                         WHERE block_id = ?1 AND font_override IS NOT NULL
                         ORDER BY created_at DESC LIMIT 1",
                        params![block_id],
                        |r| r.get(0),
                    )
                    .optional()?;
            }

            let agreement_count: i64 = conn.query_row(
                "SELECT COUNT(DISTINCT v.session_hash)
                 FROM crowd_votes v
                 JOIN annotator_sessions s ON s.session_hash = v.session_hash
                 WHERE v.block_id = ?1 AND v.proposed_text = ?2 AND s.trust_score >= 0.65",
                params![block_id, current_unicode_text],
                |r| r.get(0),
            )?;

            results.push(ExportFeedbackRow {
                block_id,
                document_id,
                pdf_path,
                page_number,
                domain_tag,
                bbox,
                raw_text,
                font_name,
                font_fingerprint,
                transcoded_text,
                vision_ocr_text,
                current_unicode_text,
                font_override,
                failure_tags: tags_set.into_iter().collect(),
                agreement_count: agreement_count.max(1) as usize,
            });
        }

        Ok(results)
    }

    pub fn list_form_schemas(&self) -> Result<Vec<FormSchemaSummary>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT pdf_sha256, title, page_count, field_count, updated_at
             FROM form_schemas
             ORDER BY updated_at DESC, pdf_sha256 ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(FormSchemaSummary {
                    pdf_sha256: r.get(0)?,
                    title: r.get(1)?,
                    page_count: r.get::<_, i64>(2)?.max(0) as usize,
                    field_count: r.get::<_, i64>(3)?.max(0) as usize,
                    updated_at: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_form_schema(&self, sha256: &str) -> Result<Option<FormSchema>> {
        let key = sha256.trim().to_ascii_lowercase();
        let raw: Option<String> = {
            let conn = self.conn.lock().unwrap();
            conn.query_row(
                "SELECT schema_json FROM form_schemas WHERE pdf_sha256 = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?
        };
        match raw {
            Some(json) => {
                let schema: FormSchema = serde_json::from_str(&json)
                    .with_context(|| format!("failed to parse stored form_schema JSON for {key}"))?;
                Ok(Some(schema))
            }
            None => Ok(None),
        }
    }

    pub fn upsert_form_schema(&self, schema: &FormSchema) -> Result<FormSchemaSummary> {
        schema.validate().map_err(|e| anyhow::anyhow!(e))?;
        let mut normalized = schema.clone();
        normalized.pdf_sha256 = schema.pdf_sha256.trim().to_ascii_lowercase();
        let schema_json = serde_json::to_string(&normalized)?;
        let field_count = normalized.fields.len();
        let conn = self.conn.lock().unwrap();
        let updated_at = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO form_schemas (pdf_sha256, title, page_count, field_count, schema_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(pdf_sha256) DO UPDATE SET
                 title = excluded.title,
                 page_count = excluded.page_count,
                 field_count = excluded.field_count,
                 schema_json = excluded.schema_json,
                 updated_at = excluded.updated_at",
            params![
                normalized.pdf_sha256,
                normalized.title,
                normalized.page_count as i64,
                field_count as i64,
                schema_json,
                updated_at,
            ],
        )?;
        Ok(FormSchemaSummary {
            pdf_sha256: normalized.pdf_sha256,
            title: normalized.title,
            page_count: normalized.page_count,
            field_count,
            updated_at,
        })
    }

    pub fn delete_form_schema(&self, sha256: &str) -> Result<bool> {
        let key = sha256.trim().to_ascii_lowercase();
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "DELETE FROM form_schemas WHERE pdf_sha256 = ?1",
            params![key],
        )?;
        Ok(changed > 0)
    }
}

pub fn hash_session_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for col in cols {
        if col? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn normalize_search_text(input: &str) -> String {
    devanagari_digits_to_ascii(input)
        .replace(['।', '॥', '–', '—'], " ")
        .to_lowercase()
}

fn sync_fts(
    conn: &Connection,
    block_id: &str,
    unicode_text: &str,
    english_text: Option<&str>,
) -> Result<()> {
    conn.execute(
        "DELETE FROM blocks_fts_v2 WHERE block_id = ?1",
        params![block_id],
    )?;
    let norm = normalize_search_text(unicode_text);
    conn.execute(
        "INSERT INTO blocks_fts_v2 (block_id, current_unicode_text, norm_text, english_text) VALUES (?1, ?2, ?3, ?4)",
        params![block_id, unicode_text, norm, english_text.unwrap_or("")],
    )?;
    Ok(())
}

fn query_next_arena_block(
    conn: &Connection,
    session_hash: &str,
    honeypot: bool,
) -> Result<Option<ArenaTaskDto>> {
    let sql = if honeypot {
        "SELECT b.id, d.id, d.filename, d.domain_tag, p.page_number, b.bbox_json,
                b.raw_text, b.font_name, b.font_fingerprint, b.transcoded_text,
                b.vision_ocr_text, b.current_unicode_text, b.confidence_score
         FROM blocks b
         JOIN pages p ON p.id = b.page_id
         JOIN documents d ON d.id = p.document_id
         WHERE b.is_honeypot = 1
           AND NOT EXISTS (
               SELECT 1 FROM crowd_votes v WHERE v.block_id = b.id AND v.session_hash = ?1
           )
         ORDER BY RANDOM()
         LIMIT 1"
    } else {
        "SELECT b.id, d.id, d.filename, d.domain_tag, p.page_number, b.bbox_json,
                b.raw_text, b.font_name, b.font_fingerprint, b.transcoded_text,
                b.vision_ocr_text, b.current_unicode_text, b.confidence_score
         FROM blocks b
         JOIN pages p ON p.id = b.page_id
         JOIN documents d ON d.id = p.document_id
         WHERE b.is_honeypot = 0
           AND b.verification_state IN ('needs_arena', 'proposed', 'unverified')
           AND NOT EXISTS (
               SELECT 1 FROM crowd_votes v WHERE v.block_id = b.id AND v.session_hash = ?1
           )
         ORDER BY
           CASE WHEN b.vision_ocr_text IS NOT NULL AND b.transcoded_text != b.vision_ocr_text THEN 0 ELSE 1 END ASC,
           CASE WHEN b.verification_state = 'needs_arena' THEN 0 WHEN b.verification_state = 'proposed' THEN 1 ELSE 2 END ASC,
           b.confidence_score ASC
         LIMIT 1"
    };

    conn.query_row(sql, params![session_hash], |r| {
        let block_id: String = r.get(0)?;
        let bbox_json: String = r.get(5)?;
        let bbox: BBox =
            serde_json::from_str(&bbox_json).unwrap_or(BBox::clamped(0.0, 0.0, 1.0, 1.0));
        Ok(ArenaTaskDto {
            crop_url: format!("/api/blocks/{block_id}/crop.png"),
            block_id,
            document_id: r.get(1)?,
            document_filename: r.get(2)?,
            domain_tag: DomainTag::from_str_lossy(&r.get::<_, String>(3)?),
            page_number: r.get::<_, i64>(4)? as usize,
            bbox,
            raw_text: r.get(6)?,
            font_name: r.get(7)?,
            font_fingerprint: r.get(8)?,
            candidate_a_transcode: r.get(9)?,
            candidate_b_vision_ocr: r.get(10)?,
            current_unicode_text: r.get(11)?,
            confidence_score: r.get::<_, f64>(12)? as f32,
        })
    })
    .optional()
    .map_err(Into::into)
}

fn row_to_document_summary(r: &rusqlite::Row<'_>) -> rusqlite::Result<DocumentSummary> {
    let bs_json = r.get_ref(7)?.as_str()?;
    let tags_json = r.get_ref(8)?.as_str()?;
    let fonts_json = r.get_ref(14)?.as_str()?;
    let page_audits_json = r.get_ref(15)?.as_str().unwrap_or("[]");
    let bs_dates: Vec<BsDateMention> = serde_json::from_str(bs_json).unwrap_or_default();
    let tags: Vec<String> = serde_json::from_str(tags_json).unwrap_or_default();

    let mut all_audits: Vec<FontAuditEntry> = Vec::new();
    for raw_page_audit in serde_json::from_str::<Vec<Option<String>>>(page_audits_json)
        .unwrap_or_default()
        .into_iter()
        .flatten()
    {
        if let Ok(entries) = serde_json::from_str::<Vec<FontAuditEntry>>(&raw_page_audit) {
            all_audits.extend(entries);
        }
    }
    let font_provenance = aggregate_document_fonts(&all_audits);
    let fonts: Vec<String> = if !font_provenance.is_empty() {
        let mut seen: HashSet<&str> = HashSet::new();
        font_provenance
            .iter()
            .filter(|fp| seen.insert(fp.display_name.as_str()))
            .map(|fp| fp.display_name.clone())
            .take(6)
            .collect()
    } else {
        serde_json::from_str::<Vec<Option<String>>>(fonts_json)
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .take(6)
            .collect()
    };
    let source_url: Option<String> = r.get(16)?;
    let pdf_path: String = r.get(17)?;

    Ok(DocumentSummary {
        id: r.get(0)?,
        filename: r.get(1)?,
        sha256: r.get(2)?,
        source_url,
        has_pdf: !pdf_path.trim().is_empty(),
        domain_tag: DomainTag::from_str_lossy(r.get_ref(3)?.as_str()?),
        is_gold_honeypot_doc: r.get::<_, i64>(4)? != 0,
        page_count: r.get::<_, i64>(5)? as usize,
        status: r.get(6)?,
        bs_dates,
        tags,
        fonts,
        font_provenance,
        notes: r.get(9)?,
        total_blocks: r.get::<_, i64>(12)? as usize,
        verified_blocks: r.get::<_, i64>(13)? as usize,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

fn get_document_summary_conn(conn: &Connection, doc_id: &str) -> Result<Option<DocumentSummary>> {
    conn.query_row(
        "SELECT
             d.id, d.filename, d.sha256, d.domain_tag, d.is_gold_honeypot_doc, d.page_count,
             d.status, d.bs_dates_json, d.tags_json, d.notes, d.created_at, d.updated_at,
             COUNT(b.id) AS total_blocks,
             COALESCE(SUM(CASE WHEN b.verification_state = 'verified_gold' THEN 1 ELSE 0 END), 0) AS verified_blocks,
             json_group_array(DISTINCT b.font_name) AS fonts_json,
             (SELECT json_group_array(p2.font_audit_json) FROM pages p2 WHERE p2.document_id = d.id) AS page_audits_json,
             d.source_url, d.pdf_path
         FROM documents d
         LEFT JOIN pages p ON p.document_id = d.id
         LEFT JOIN blocks b ON b.page_id = p.id
         WHERE d.id = ?1
         GROUP BY d.id",
        params![doc_id],
        row_to_document_summary,
    )
    .optional()
    .map_err(Into::into)
}

fn backfill_missing_block_styles(conn: &Connection) -> Result<()> {
    let missing: i64 = conn.query_row(
        "SELECT COUNT(*) FROM blocks WHERE style_json = '' OR style_json = '{}'",
        [],
        |r| r.get(0),
    )?;
    if missing == 0 {
        return Ok(());
    }
    let mut page_stmt = conn.prepare("SELECT id, width_pt, height_pt FROM pages")?;
    let pages: Vec<(String, f32, f32)> = page_stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)? as f32,
                r.get::<_, f64>(2)? as f32,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(page_stmt);

    for (pid, pw, ph) in pages {
        let mut bstmt = conn.prepare(
            "SELECT id, bbox_json, font_name, current_unicode_text, style_json
             FROM blocks WHERE page_id = ?1",
        )?;
        let rows: Vec<(String, BBox, String, String, String)> = bstmt
            .query_map(params![pid], |r| {
                let bjson: String = r.get(1)?;
                let bbox: BBox =
                    serde_json::from_str(&bjson).unwrap_or(BBox::clamped(0.08, 0.08, 0.92, 0.11));
                Ok((r.get(0)?, bbox, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(bstmt);

        if rows.is_empty() {
            continue;
        }
        let mut heights: Vec<f32> = rows
            .iter()
            .map(|r| (r.1.y1 - r.1.y0).abs() * ph)
            .filter(|&h| h > 4.0)
            .collect();
        heights.sort_by(|a, b| a.total_cmp(b));
        let med_h = if heights.is_empty() {
            16.0
        } else {
            heights[heights.len() / 2]
        };
        let mut lefts: Vec<f32> = rows.iter().map(|r| r.1.x0).filter(|&x| x < 0.25).collect();
        lefts.sort_by(|a, b| a.total_cmp(b));
        let left_x0 = lefts.first().copied().unwrap_or(0.08);

        for (bid, bbox, font_name, text, existing_style) in rows {
            if !existing_style.is_empty() && existing_style != "{}" {
                continue;
            }
            let st = BlockStyle::infer_from_geometry(bbox, pw, ph, &font_name, &text, med_h, left_x0);
            let sjson = serde_json::to_string(&st)?;
            conn.execute(
                "UPDATE blocks SET style_json = ?2 WHERE id = ?1",
                params![bid, sjson],
            )?;
        }
    }
    Ok(())
}

fn row_to_block_dto(r: &rusqlite::Row<'_>) -> rusqlite::Result<BlockDto> {
    row_to_block_dto_offset(r, 0)
}

fn row_to_block_dto_offset(r: &rusqlite::Row<'_>, off: usize) -> rusqlite::Result<BlockDto> {
    let bbox_json = r.get_ref(off + 3)?.as_str()?;
    let bbox: BBox = serde_json::from_str(bbox_json).unwrap_or(BBox::clamped(0.0, 0.0, 1.0, 1.0));
    let style_json = r
        .get_ref(off + 14)
        .ok()
        .and_then(|v| v.as_str().ok())
        .unwrap_or("");
    let style: BlockStyle = if style_json.trim().is_empty() {
        BlockStyle::default()
    } else {
        serde_json::from_str(style_json).unwrap_or_default()
    };
    Ok(BlockDto {
        id: r.get(off)?,
        page_id: r.get(off + 1)?,
        block_order: r.get::<_, i64>(off + 2)? as usize,
        bbox,
        raw_text: r.get(off + 4)?,
        font_name: r.get(off + 5)?,
        font_fingerprint: r.get(off + 6)?,
        transcoded_text: r.get(off + 7)?,
        vision_ocr_text: r.get(off + 8)?,
        current_unicode_text: r.get(off + 9)?,
        english_text: r.get(off + 10)?,
        confidence_score: r.get::<_, f64>(off + 11)? as f32,
        verification_state: VerificationState::from_str_lossy(r.get_ref(off + 12)?.as_str()?),
        is_honeypot: r.get::<_, i64>(off + 13)? != 0,
        style,
    })
}

/// Kept for clarity on ArenaCandidateChoice usage.
#[allow(dead_code)]
fn _choice_check(_c: ArenaCandidateChoice) {}

#[cfg(test)]
mod tests {
    use super::*;
    use akshar_pdf::{ExtractedBlock, ExtractedPage};
    use akshar_types::{ConfidenceReport, FontResolutionTier};

    fn sample_block(order: usize, font: &str, text: &str) -> ExtractedBlock {
        ExtractedBlock {
            block_order: order,
            bbox: BBox::clamped(0.1, 0.1 + order as f32 * 0.05, 0.8, 0.14 + order as f32 * 0.05),
            raw_text: text.to_string(),
            font_name: font.to_string(),
            font_fingerprint: String::new(),
            resolved_font: LegacyFont::Unicode,
            resolution_tier: FontResolutionTier::AlreadyUnicode,
            transcoded_text: text.to_string(),
            confidence: ConfidenceReport::perfect(),
            style: BlockStyle::default(),
        }
    }

    #[test]
    fn aggregated_list_detail_and_fuzzy_search_edge_cases() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("test.sqlite")).unwrap();

        assert!(db.get_document_summary("missing-id").unwrap().is_none());
        assert!(db.get_document_detail("missing-id").unwrap().is_none());

        // Doc 1: 2 pages, page 1 has 8 blocks with 7 distinct fonts, page 2 has 0 blocks
        let doc1_ext = ExtractedDocument {
            page_count: 2,
            pages: vec![
                ExtractedPage {
                    page_number: 1,
                    width_pt: 595.0,
                    height_pt: 842.0,
                    extraction_mode: "native_spans".to_string(),
                    font_audit: Vec::new(),
                    raw_spans: Vec::new(),
                    blocks: (0..7)
                        .map(|i| {
                            let text = if i == 0 {
                                "सम्झौता पत्र तथा कार्यालय"
                            } else {
                                "नेपाल सरकार"
                            };
                            sample_block(i, &format!("Font{i}"), text)
                        })
                        .collect(),
                },
                ExtractedPage {
                    page_number: 2,
                    width_pt: 595.0,
                    height_pt: 842.0,
                    extraction_mode: "native_spans".to_string(),
                    font_audit: Vec::new(),
                    raw_spans: Vec::new(),
                    blocks: Vec::new(),
                },
            ],
            bs_dates: Vec::new(),
        };
        let d1 = db
            .insert_extracted_document(
                "doc1.pdf",
                "sha1",
                DomainTag::Rajpatra,
                false,
                "/tmp/doc1.pdf",
                &doc1_ext,
            )
            .unwrap();
        assert_eq!(d1.total_blocks, 7);
        assert_eq!(d1.verified_blocks, 0);
        assert_eq!(d1.fonts.len(), 6);

        // Doc 2: 0 pages / 0 blocks (tests LEFT JOIN NULL handling)
        let doc2_ext = ExtractedDocument {
            page_count: 0,
            pages: Vec::new(),
            bs_dates: Vec::new(),
        };
        let d2 = db
            .insert_extracted_document(
                "empty.pdf",
                "sha2",
                DomainTag::Private,
                false,
                "/tmp/empty.pdf",
                &doc2_ext,
            )
            .unwrap();
        assert_eq!(d2.total_blocks, 0);
        assert_eq!(d2.verified_blocks, 0);
        assert!(d2.fonts.is_empty());

        // list_documents without and with domain filter
        let all = db.list_documents(None).unwrap();
        assert_eq!(all.len(), 2);
        let rajpatra = db.list_documents(Some("rajpatra")).unwrap();
        assert_eq!(rajpatra.len(), 1);
        assert_eq!(rajpatra[0].id, d1.id);
        assert_eq!(rajpatra[0].total_blocks, 7);
        assert_eq!(rajpatra[0].fonts.len(), 6);

        // get_document_detail preserves page order, block order, AND empty page 2
        let detail = db.get_document_detail(&d1.id).unwrap().unwrap();
        assert_eq!(detail.pages.len(), 2);
        assert_eq!(detail.pages[0].page.page_number, 1);
        assert_eq!(detail.pages[0].blocks.len(), 7);
        assert_eq!(detail.pages[1].page.page_number, 2);
        assert!(detail.pages[1].blocks.is_empty());

        // Mark one block verified and re-check aggregated verified_blocks count
        let blk0_id = &detail.pages[0].blocks[0].id;
        db.update_block(
            blk0_id,
            &UpdateBlockRequest {
                current_unicode_text: "सम्झौता पत्र तथा कार्यालय".to_string(),
                english_text: None,
                font_override: None,
                reason: Some("test".to_string()),
                mark_verified: Some(true),
                verification_action: None,
                style: None,
            },
        )
        .unwrap();
        let updated_list = db.list_documents(Some("rajpatra")).unwrap();
        assert_eq!(updated_list[0].verified_blocks, 1);

        // Default Exact mode does NOT fuzzy-match Romanized `samjhauta` -> `सम्झौता`
        let exact_hits = db
            .search_blocks("samjhauta", 10, SearchOptions::default())
            .unwrap();
        assert!(exact_hits.is_empty());

        // Opt-in Fuzzy search matches Romanized `samjhauta` -> `सम्झौता` (runs outside mutex, parses bbox only for hits)
        let fuzzy_hits = db
            .search_blocks(
                "samjhauta",
                10,
                SearchOptions {
                    fuzzy: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(fuzzy_hits.len(), 1);
        assert_eq!(fuzzy_hits[0].block_id, *blk0_id);
        assert!(fuzzy_hits[0].bbox.is_some());
    }

    #[test]
    fn search_blocks_numeric_exact_regex_case_and_whole_word() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("search.sqlite")).unwrap();

        let ext = ExtractedDocument {
            page_count: 1,
            pages: vec![ExtractedPage {
                page_number: 1,
                width_pt: 595.0,
                height_pt: 842.0,
                extraction_mode: "native_spans".to_string(),
                font_audit: Vec::new(),
                raw_spans: Vec::new(),
                blocks: vec![
                    sample_block(0, "Preeti", "दफा ५९१ बमोजिम Nepal Rajpatra"),
                    sample_block(1, "Preeti", "दफा ५९२ तथा १५९१ र ९१"),
                    sample_block(2, "Preeti", "Section 591 and nepal rajpatra"),
                    sample_block(3, "Preeti", "नेपालको संविधान २०८२"),
                ],
            }],
            bs_dates: Vec::new(),
        };
        let doc = db
            .insert_extracted_document("statute.pdf", "sha-s", DomainTag::Rajpatra, false, "/tmp/s.pdf", &ext)
            .unwrap();
        let blocks = db.get_document_detail(&doc.id).unwrap().unwrap().pages[0].blocks.clone();

        // Exact numeric search finds ASCII 591, Devanagari ५९१, and substring १५९१ — NEVER ५९२ or ९१
        let hits_591 = db
            .search_blocks("591", 10, SearchOptions::default())
            .unwrap();
        let ids_591: HashSet<&str> = hits_591.iter().map(|h| h.block_id.as_str()).collect();
        assert!(ids_591.contains(blocks[0].id.as_str()));
        assert!(ids_591.contains(blocks[1].id.as_str())); // contains १५९१
        assert!(ids_591.contains(blocks[2].id.as_str()));
        assert!(!ids_591.contains(blocks[3].id.as_str()));

        // Whole-word numeric search skips FTS5 and excludes १५९१!
        let hits_591_ww = db
            .search_blocks(
                "591",
                10,
                SearchOptions {
                    whole_word: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let ids_591_ww: HashSet<&str> = hits_591_ww.iter().map(|h| h.block_id.as_str()).collect();
        assert_eq!(ids_591_ww.len(), 2);
        assert!(ids_591_ww.contains(blocks[0].id.as_str()));
        assert!(ids_591_ww.contains(blocks[2].id.as_str()));
        assert!(!ids_591_ww.contains(blocks[1].id.as_str()));

        // Case-sensitive search skips FTS5 and distinguishes `Nepal` vs `nepal`
        let hits_cs = db
            .search_blocks(
                "Nepal",
                10,
                SearchOptions {
                    case_sensitive: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(hits_cs.len(), 1);
        assert_eq!(hits_cs[0].block_id, blocks[0].id);

        // Regex search skips FTS5 and supports Devanagari classes + alternation
        let hits_re = db
            .search_blocks(
                r"दफा\s+[०-९0-9]+",
                10,
                SearchOptions {
                    regex: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(hits_re.len(), 2);

        // Invalid regex returns Err cleanly
        assert!(
            db.search_blocks(
                "[unclosed",
                10,
                SearchOptions {
                    regex: true,
                    ..Default::default()
                },
            )
            .is_err()
        );
    }

    #[test]
    fn list_and_summary_aggregate_exact_font_provenance_across_pages() {
        use akshar_pdf::{ExtractedBlock, ExtractedDocument, ExtractedPage};
        use akshar_types::{CmapHealth, ConfidenceReport, FontEncodingKind, FontResolutionTier};

        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("prov.sqlite")).unwrap();

        let mk_block = |order: usize, font_name: &str, resolved: LegacyFont, text: &str| ExtractedBlock {
            block_order: order,
            bbox: BBox::clamped(0.1, 0.1 + order as f32 * 0.05, 0.9, 0.14 + order as f32 * 0.05),
            raw_text: text.to_string(),
            font_name: font_name.to_string(),
            font_fingerprint: format!("fp-{font_name}"),
            resolved_font: resolved,
            resolution_tier: FontResolutionTier::FontNameMatch,
            transcoded_text: text.to_string(),
            confidence: ConfidenceReport::perfect(),
            style: BlockStyle::default(),
        };

        let extracted = ExtractedDocument {
            page_count: 2,
            pages: vec![
                ExtractedPage {
                    page_number: 1,
                    width_pt: 595.0,
                    height_pt: 842.0,
                    extraction_mode: "unicode_cmap_repaired".to_string(),
                    font_audit: vec![
                        FontAuditEntry {
                            raw_font_name: "ABCDEE+Kalimati".to_string(),
                            font_fingerprint: "fp-kal".to_string(),
                            resolved_font: LegacyFont::Unicode,
                            tier: FontResolutionTier::FontNameMatch,
                            span_count: 50,
                            cmap_health: CmapHealth::Ok,
                            recovered_cid_count: 0,
                            unresolved_cid_count: 0,
                        },
                        FontAuditEntry {
                            raw_font_name: "BCDEFG+Preeti".to_string(),
                            font_fingerprint: "fp-preeti".to_string(),
                            resolved_font: LegacyFont::Preeti,
                            tier: FontResolutionTier::FontNameMatch,
                            span_count: 25,
                            cmap_health: CmapHealth::Ok,
                            recovered_cid_count: 0,
                            unresolved_cid_count: 0,
                        },
                    ],
                    raw_spans: Vec::new(),
                    blocks: vec![
                        mk_block(0, "ABCDEE+Kalimati", LegacyFont::Unicode, "नेपाल सरकार"),
                        mk_block(1, "BCDEFG+Preeti", LegacyFont::Preeti, "नेपाल राजपत्र"),
                    ],
                },
                ExtractedPage {
                    page_number: 2,
                    width_pt: 595.0,
                    height_pt: 842.0,
                    extraction_mode: "unicode_cmap_repaired".to_string(),
                    font_audit: vec![
                        FontAuditEntry {
                            raw_font_name: "XYZUVW+Kalimati".to_string(),
                            font_fingerprint: "fp-kal".to_string(),
                            resolved_font: LegacyFont::Unicode,
                            tier: FontResolutionTier::FontNameMatch,
                            span_count: 40,
                            cmap_health: CmapHealth::PartialToUnicodeRepaired,
                            recovered_cid_count: 9,
                            unresolved_cid_count: 0,
                        },
                        FontAuditEntry {
                            raw_font_name: "TimesNewRomanPSMT".to_string(),
                            font_fingerprint: "fp-tnr".to_string(),
                            resolved_font: LegacyFont::Latin,
                            tier: FontResolutionTier::PreservedLatin,
                            span_count: 10,
                            cmap_health: CmapHealth::Ok,
                            recovered_cid_count: 0,
                            unresolved_cid_count: 0,
                        },
                    ],
                    raw_spans: Vec::new(),
                    blocks: vec![mk_block(0, "XYZUVW+Kalimati", LegacyFont::Unicode, "आर्थिक ऐन")],
                },
            ],
            bs_dates: Vec::new(),
        };

        let inserted = db
            .insert_extracted_document(
                "mixed_fonts.pdf",
                "sha-mixed",
                DomainTag::Rajpatra,
                false,
                "/tmp/mixed_fonts.pdf",
                &extracted,
            )
            .unwrap();

        assert_eq!(inserted.fonts, vec!["Kalimati", "Preeti", "TimesNewRomanPSMT"]);
        assert_eq!(inserted.font_provenance.len(), 3);
        assert_eq!(inserted.font_provenance[0].display_name, "Kalimati");
        assert_eq!(inserted.font_provenance[0].encoding, FontEncodingKind::Unicode);
        assert_eq!(inserted.font_provenance[0].span_count, 90);
        assert_eq!(
            inserted.font_provenance[0].cmap_health,
            CmapHealth::PartialToUnicodeRepaired
        );
        assert_eq!(inserted.font_provenance[0].recovered_cid_count, 9);
        assert_eq!(
            inserted.font_provenance[0].provenance_tag(),
            "Unicode · CMap repaired"
        );

        assert_eq!(inserted.font_provenance[1].display_name, "Preeti");
        assert_eq!(
            inserted.font_provenance[1].encoding,
            FontEncodingKind::LegacyAscii
        );
        assert_eq!(inserted.font_provenance[1].provenance_tag(), "ASCII");

        assert_eq!(inserted.font_provenance[2].display_name, "TimesNewRomanPSMT");
        assert_eq!(inserted.font_provenance[2].encoding, FontEncodingKind::Latin);
        assert_eq!(inserted.font_provenance[2].provenance_tag(), "Latin");

        // Verify list_documents and get_document_detail return identical provenance
        let listed = db.list_documents(None).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].font_provenance, inserted.font_provenance);

        let detail = db.get_document_detail(&inserted.id).unwrap().unwrap();
        assert_eq!(detail.document.font_provenance, inserted.font_provenance);
        assert_eq!(detail.pages[0].page.font_audit.len(), 2);
        assert_eq!(detail.pages[1].page.font_audit.len(), 2);
    }

    #[test]
    fn document_summary_deserializes_legacy_json_without_font_provenance() {
        let legacy_json = serde_json::json!({
            "id": "doc-legacy",
            "filename": "old.pdf",
            "sha256": "deadbeef",
            "domain_tag": "private",
            "is_gold_honeypot_doc": false,
            "page_count": 1,
            "status": "ingested",
            "bs_dates": [],
            "tags": [],
            "fonts": ["Preeti", "Kalimati"],
            "notes": "",
            "total_blocks": 2,
            "verified_blocks": 0,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        });
        let summary: DocumentSummary = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(summary.fonts, vec!["Preeti", "Kalimati"]);
        assert!(summary.font_provenance.is_empty());
    }

    #[test]
    fn issue37_verification_action_rollback_demotes_and_translate_preserves_nepali() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("issue37.sqlite")).unwrap();
        let page = akshar_pdf::ExtractedPage {
            page_number: 1,
            width_pt: 612.0,
            height_pt: 792.0,
            extraction_mode: "native".to_string(),
            font_audit: vec![],
            raw_spans: vec![],
            blocks: vec![akshar_pdf::ExtractedBlock {
                block_order: 0,
                bbox: akshar_types::BBox::clamped(0.1, 0.1, 0.8, 0.2),
                raw_text: "g]kfn".to_string(),
                font_name: "Preeti".to_string(),
                font_fingerprint: "fp1".to_string(),
                resolved_font: akshar_types::LegacyFont::Preeti,
                resolution_tier: akshar_types::FontResolutionTier::FontNameMatch,
                transcoded_text: "नेपाल".to_string(),
                confidence: akshar_types::ConfidenceReport::perfect(),
                style: akshar_types::BlockStyle::default(),
            }],
        };
        let extracted = akshar_pdf::ExtractedDocument {
            page_count: 1,
            pages: vec![page],
            bs_dates: vec![],
        };
        let summary = db
            .insert_extracted_document("test.pdf", "sha", DomainTag::Private, false, "", &extracted)
            .unwrap();
        let blk_id = db.get_document_detail(&summary.id).unwrap().unwrap().pages[0].blocks[0]
            .id
            .clone();

        // 1. Mark verified -> VerifiedGold
        let verified = db
            .update_block(
                &blk_id,
                &UpdateBlockRequest {
                    current_unicode_text: "नेपाल सरकार".to_string(),
                    english_text: None,
                    font_override: None,
                    reason: Some("verify".to_string()),
                    mark_verified: None,
                    verification_action: Some(akshar_types::VerificationAction::MarkVerified),
                    style: None,
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(verified.verification_state, VerificationState::VerifiedGold);

        // 2. Formatting/Save with Preserve (and legacy mark_verified: Some(false)) keeps VerifiedGold
        let styled = db
            .update_block(
                &blk_id,
                &UpdateBlockRequest {
                    current_unicode_text: "नेपाल सरकार".to_string(),
                    english_text: None,
                    font_override: None,
                    reason: Some("format".to_string()),
                    mark_verified: Some(false),
                    verification_action: None,
                    style: None,
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(styled.verification_state, VerificationState::VerifiedGold);

        // 3. set_block_english_text does NOT overwrite concurrent Nepali edit
        db.update_block(
            &blk_id,
            &UpdateBlockRequest {
                current_unicode_text: "नेपाल सरकार संशोधित".to_string(),
                english_text: None,
                font_override: None,
                reason: Some("concurrent_edit".to_string()),
                mark_verified: None,
                verification_action: Some(akshar_types::VerificationAction::Preserve),
                style: None,
            },
        )
        .unwrap();
        let translated = db
            .set_block_english_text(&blk_id, "Government of Nepal")
            .unwrap()
            .unwrap();
        assert_eq!(translated.current_unicode_text, "नेपाल सरकार संशोधित");
        assert_eq!(translated.english_text.as_deref(), Some("Government of Nepal"));
        assert_eq!(translated.verification_state, VerificationState::VerifiedGold);

        // 4. rollback_revision demotes VerifiedGold -> Unverified atomically
        let revs = db.list_revisions(&blk_id).unwrap();
        let rolled = db
            .rollback_revision(&blk_id, &revs[0].id)
            .unwrap()
            .unwrap();
        assert_eq!(rolled.verification_state, VerificationState::Unverified);
    }

    fn insert_single_block_doc(db: &Database, sha: &str, text: &str) -> (String, String) {
        let page = akshar_pdf::ExtractedPage {
            page_number: 1,
            width_pt: 612.0,
            height_pt: 792.0,
            extraction_mode: "native".to_string(),
            font_audit: vec![],
            raw_spans: vec![],
            blocks: vec![akshar_pdf::ExtractedBlock {
                block_order: 0,
                bbox: akshar_types::BBox::clamped(0.1, 0.1, 0.8, 0.2),
                raw_text: "g]kfn".to_string(),
                font_name: "Preeti".to_string(),
                font_fingerprint: "fp-issue42".to_string(),
                resolved_font: akshar_types::LegacyFont::Preeti,
                resolution_tier: akshar_types::FontResolutionTier::FontNameMatch,
                transcoded_text: text.to_string(),
                confidence: akshar_types::ConfidenceReport {
                    score: 0.4,
                    issues: vec![],
                    needs_review: true,
                },
                style: akshar_types::BlockStyle::default(),
            }],
        };
        let extracted = akshar_pdf::ExtractedDocument {
            page_count: 1,
            pages: vec![page],
            bs_dates: vec![],
        };
        let summary = db
            .insert_extracted_document("issue42.pdf", sha, DomainTag::Rajpatra, false, "", &extracted)
            .unwrap();
        let blk_id = db.get_document_detail(&summary.id).unwrap().unwrap().pages[0].blocks[0]
            .id
            .clone();
        (summary.id, blk_id)
    }

    #[test]
    fn issue42_unique_vote_constraint_rejects_double_vote_and_rolls_back() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("issue42_unique.sqlite")).unwrap();
        let (doc_id, blk_id) = insert_single_block_doc(&db, "sha-unique", "नेपाल");

        // Fresh documents default to fail-closed 'private' license_tag.
        let license: String = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT license_tag FROM documents WHERE id = ?1",
                params![doc_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(license, "private");

        let req = ArenaVoteRequest {
            block_id: blk_id.clone(),
            session_token: "sess-alpha".to_string(),
            candidate_chosen: ArenaCandidateChoice::CustomEdit,
            proposed_text: "नेपाल सरकार".to_string(),
            font_override: None,
            failure_tags: vec![],
        };
        let first = db.record_arena_vote(&req).unwrap();
        assert!(first.accepted);
        assert_eq!(first.new_verification_state, VerificationState::Proposed);
        assert_eq!(first.agreement_count, 1);

        // Second vote from the exact same session must fail and not mutate vote count or state.
        let dup_err = db.record_arena_vote(&req).unwrap_err();
        assert!(
            dup_err.to_string().contains("duplicate vote"),
            "expected duplicate vote error, got: {dup_err}"
        );
        let stats = db.arena_stats().unwrap();
        assert_eq!(stats.total_votes, 1);
        let total_votes: i64 = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT total_votes FROM annotator_sessions WHERE session_hash = ?1",
                params![hash_session_token("sess-alpha")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(total_votes, 1);
    }

    #[test]
    fn issue42_migration_dedupes_existing_votes_and_adds_private_license_tag() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("legacy_issue42.sqlite");

        // Create a legacy schema without documents.license_tag and without idx_votes_unique_session.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE documents (
                    id TEXT PRIMARY KEY,
                    filename TEXT NOT NULL,
                    sha256 TEXT NOT NULL,
                    domain_tag TEXT NOT NULL DEFAULT 'private',
                    is_gold_honeypot_doc INTEGER NOT NULL DEFAULT 0,
                    page_count INTEGER NOT NULL DEFAULT 1,
                    status TEXT NOT NULL DEFAULT 'ingested',
                    bs_dates_json TEXT NOT NULL DEFAULT '[]',
                    tags_json TEXT NOT NULL DEFAULT '[]',
                    notes TEXT NOT NULL DEFAULT '',
                    pdf_path TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE pages (
                    id TEXT PRIMARY KEY,
                    document_id TEXT NOT NULL REFERENCES documents(id) ON DELETE CASCADE,
                    page_number INTEGER NOT NULL,
                    extraction_mode TEXT NOT NULL DEFAULT 'native_spans',
                    font_audit_json TEXT NOT NULL DEFAULT '[]',
                    approved INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE blocks (
                    id TEXT PRIMARY KEY,
                    page_id TEXT NOT NULL REFERENCES pages(id) ON DELETE CASCADE,
                    block_order INTEGER NOT NULL,
                    bbox_json TEXT NOT NULL,
                    raw_text TEXT NOT NULL,
                    font_name TEXT NOT NULL,
                    font_fingerprint TEXT NOT NULL DEFAULT '',
                    transcoded_text TEXT NOT NULL,
                    vision_ocr_text TEXT,
                    current_unicode_text TEXT NOT NULL,
                    english_text TEXT,
                    confidence_score REAL NOT NULL DEFAULT 1.0,
                    verification_state TEXT NOT NULL DEFAULT 'unverified',
                    is_honeypot INTEGER NOT NULL DEFAULT 0,
                    honeypot_gold_text TEXT
                );
                CREATE TABLE annotator_sessions (
                    session_hash TEXT PRIMARY KEY,
                    honeypots_seen INTEGER NOT NULL DEFAULT 0,
                    honeypots_passed INTEGER NOT NULL DEFAULT 0,
                    trust_score REAL NOT NULL DEFAULT 0.85,
                    total_votes INTEGER NOT NULL DEFAULT 0,
                    last_active_at TEXT NOT NULL
                );
                CREATE TABLE crowd_votes (
                    id TEXT PRIMARY KEY,
                    block_id TEXT NOT NULL REFERENCES blocks(id) ON DELETE CASCADE,
                    session_hash TEXT NOT NULL REFERENCES annotator_sessions(session_hash),
                    candidate_chosen TEXT NOT NULL,
                    proposed_text TEXT NOT NULL,
                    font_override TEXT,
                    failure_tags_json TEXT NOT NULL DEFAULT '[]',
                    created_at TEXT NOT NULL
                );
                INSERT INTO documents VALUES ('d1','old.pdf','sha1','rajpatra',0,1,'ingested','[]','[]','','','2026-01-01','2026-01-01');
                INSERT INTO pages VALUES ('p1','d1',1,'native','[]',0);
                INSERT INTO blocks VALUES ('b1','p1',0,'{"x0":0,"y0":0,"x1":1,"y1":1}','raw','Preeti','fp','नेपाल',NULL,'नेपाल',NULL,0.5,'needs_arena',0,NULL);
                INSERT INTO annotator_sessions VALUES ('s1',0,0,0.85,2,'2026-01-01');
                INSERT INTO crowd_votes VALUES ('v1','b1','s1','custom_edit','प्रथम',NULL,'[]','2026-01-01T00:00:00Z');
                INSERT INTO crowd_votes VALUES ('v2','b1','s1','custom_edit','द्वितीय',NULL,'[]','2026-01-01T00:01:00Z');
                "#,
            )
            .unwrap();
        }

        // Re-opening through Database::open must dedupe (keeping earliest vote 'v1'),
        // create the unique index, and add license_tag defaulting to 'private'.
        let db = Database::open(&db_path).unwrap();
        let conn = db.conn.lock().unwrap();
        let votes: Vec<(String, String)> = conn
            .prepare("SELECT id, proposed_text FROM crowd_votes")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(votes, vec![("v1".to_string(), "प्रथम".to_string())]);

        let license: String = conn
            .query_row("SELECT license_tag FROM documents WHERE id = 'd1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(license, "private");

        // Index must now reject direct duplicate SQL inserts too.
        let dup_insert = conn.execute(
            "INSERT INTO crowd_votes VALUES ('v3','b1','s1','custom_edit','तृतीय',NULL,'[]','2026-01-01T00:02:00Z')",
            [],
        );
        assert!(dup_insert.is_err());
    }

    #[test]
    fn issue42_transactional_consensus_and_immutable_verified_gold() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("issue42_consensus.sqlite")).unwrap();
        let (_, blk_id) = insert_single_block_doc(&db, "sha-consensus", "नेपाल");

        // Vote 1 from trusted session A -> Proposed
        let r1 = db
            .record_arena_vote(&ArenaVoteRequest {
                block_id: blk_id.clone(),
                session_token: "sess-a".to_string(),
                candidate_chosen: ArenaCandidateChoice::CustomEdit,
                proposed_text: "नेपाल सरकार".to_string(),
                font_override: None,
                failure_tags: vec![],
            })
            .unwrap();
        assert!(!r1.promoted_to_gold);
        assert_eq!(r1.new_verification_state, VerificationState::Proposed);

        // Vote 2 from trusted session B agreeing -> VerifiedGold + revision + FTS updated
        let r2 = db
            .record_arena_vote(&ArenaVoteRequest {
                block_id: blk_id.clone(),
                session_token: "sess-b".to_string(),
                candidate_chosen: ArenaCandidateChoice::CustomEdit,
                proposed_text: "नेपाल सरकार".to_string(),
                font_override: None,
                failure_tags: vec![],
            })
            .unwrap();
        assert!(r2.promoted_to_gold);
        assert_eq!(r2.new_verification_state, VerificationState::VerifiedGold);
        assert_eq!(r2.agreement_count, 2);
        assert_eq!(db.list_revisions(&blk_id).unwrap().len(), 1);

        // Vote 3 from session C against immutable VerifiedGold must be rejected with zero side effects.
        let err = db
            .record_arena_vote(&ArenaVoteRequest {
                block_id: blk_id.clone(),
                session_token: "sess-c".to_string(),
                candidate_chosen: ArenaCandidateChoice::CustomEdit,
                proposed_text: "गलत पाठ".to_string(),
                font_override: None,
                failure_tags: vec![],
            })
            .unwrap_err();
        assert!(
            err.to_string().contains("immutable verified_gold"),
            "expected immutable verified_gold error, got: {err}"
        );
        assert_eq!(db.arena_stats().unwrap().total_votes, 2);
        assert_eq!(db.list_revisions(&blk_id).unwrap().len(), 1);
        let (text, state): (String, String) = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT current_unicode_text, verification_state FROM blocks WHERE id = ?1",
                params![blk_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(text, "नेपाल सरकार");
        assert_eq!(state, "verified_gold");
    }

    #[test]
    fn issue42_honeypot_trust_score_clamped_and_excludes_untrusted_from_consensus() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("issue42_honeypot.sqlite")).unwrap();
        let (_, hp1) = insert_single_block_doc(&db, "sha-hp1", "संविधान");
        let (_, hp2) = insert_single_block_doc(&db, "sha-hp2", "ऐन");
        let (_, target) = insert_single_block_doc(&db, "sha-target", "नेपाल");

        db.set_block_honeypot(&hp1, "संविधान").unwrap();
        db.set_block_honeypot(&hp2, "ऐन").unwrap();

        // Wrong answer on honeypot (marked verified_gold + is_honeypot=1) is accepted for calibration
        // and drops trust from 0.85 -> 0.35 (below 0.65 trust gate).
        let fail1 = db
            .record_arena_vote(&ArenaVoteRequest {
                block_id: hp1.clone(),
                session_token: "spammer".to_string(),
                candidate_chosen: ArenaCandidateChoice::CustomEdit,
                proposed_text: "गलत".to_string(),
                font_override: None,
                failure_tags: vec![],
            })
            .unwrap();
        assert!(fail1.accepted);
        assert!((fail1.session_trust_score - 0.35).abs() < 1e-5);

        // Duplicate honeypot vote from same session is rejected without changing trust_score.
        assert!(
            db.record_arena_vote(&ArenaVoteRequest {
                block_id: hp1,
                session_token: "spammer".to_string(),
                candidate_chosen: ArenaCandidateChoice::CustomEdit,
                proposed_text: "संविधान".to_string(),
                font_override: None,
                failure_tags: vec![],
            })
            .is_err()
        );

        // Second wrong honeypot clamps trust score strictly at MIN_TRUST_SCORE (0.1).
        let fail2 = db
            .record_arena_vote(&ArenaVoteRequest {
                block_id: hp2,
                session_token: "spammer".to_string(),
                candidate_chosen: ArenaCandidateChoice::CustomEdit,
                proposed_text: "गलत".to_string(),
                font_override: None,
                failure_tags: vec![],
            })
            .unwrap();
        assert!((fail2.session_trust_score - 0.1).abs() < 1e-5);

        // One trusted vote + one untrusted spammer vote must NOT reach consensus K=2.
        let trusted_vote = db
            .record_arena_vote(&ArenaVoteRequest {
                block_id: target.clone(),
                session_token: "trusted".to_string(),
                candidate_chosen: ArenaCandidateChoice::CustomEdit,
                proposed_text: "नेपाल राजपत्र".to_string(),
                font_override: None,
                failure_tags: vec![],
            })
            .unwrap();
        assert_eq!(trusted_vote.agreement_count, 1);
        assert!(!trusted_vote.promoted_to_gold);

        let spammer_vote = db
            .record_arena_vote(&ArenaVoteRequest {
                block_id: target,
                session_token: "spammer".to_string(),
                candidate_chosen: ArenaCandidateChoice::CustomEdit,
                proposed_text: "नेपाल राजपत्र".to_string(),
                font_override: None,
                failure_tags: vec![],
            })
            .unwrap();
        assert_eq!(spammer_vote.agreement_count, 1);
        assert!(!spammer_vote.promoted_to_gold);
        assert_eq!(spammer_vote.new_verification_state, VerificationState::Proposed);
    }

    #[test]
    fn issue42_demoted_block_with_prior_vote_reaches_consensus_without_wedge() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("issue42_demoted.sqlite")).unwrap();
        let (_, blk_id) = insert_single_block_doc(&db, "sha-demoted", "नेपाल");

        // Vote 1 from trusted session A -> Proposed
        let r1 = db
            .record_arena_vote(&ArenaVoteRequest {
                block_id: blk_id.clone(),
                session_token: "sess-a".to_string(),
                candidate_chosen: ArenaCandidateChoice::CustomEdit,
                proposed_text: "नेपाल सरकार".to_string(),
                font_override: None,
                failure_tags: vec![],
            })
            .unwrap();
        assert_eq!(r1.new_verification_state, VerificationState::Proposed);
        assert!(!r1.promoted_to_gold);

        // Explicit Workbench DemoteToUnverified resets verification_state = 'unverified'
        // while leaving the prior crowd_votes row intact.
        let demoted = db
            .update_block(
                &blk_id,
                &UpdateBlockRequest {
                    current_unicode_text: "नेपाल".to_string(),
                    english_text: None,
                    font_override: None,
                    reason: Some("demote".to_string()),
                    mark_verified: None,
                    verification_action: Some(akshar_types::VerificationAction::DemoteToUnverified),
                    style: None,
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(demoted.verification_state, VerificationState::Unverified);

        // Agreeing Vote 2 from trusted session B must step Unverified -> ConsensusPending -> VerifiedGold
        // instead of wedging with InvalidTransition.
        let r2 = db
            .record_arena_vote(&ArenaVoteRequest {
                block_id: blk_id.clone(),
                session_token: "sess-b".to_string(),
                candidate_chosen: ArenaCandidateChoice::CustomEdit,
                proposed_text: "नेपाल सरकार".to_string(),
                font_override: None,
                failure_tags: vec![],
            })
            .unwrap();
        assert!(r2.promoted_to_gold);
        assert_eq!(r2.new_verification_state, VerificationState::VerifiedGold);
        assert_eq!(r2.agreement_count, 2);

        // Once promoted to VerifiedGold, subsequent ordinary votes are rejected again.
        let r3 = db.record_arena_vote(&ArenaVoteRequest {
            block_id: blk_id,
            session_token: "sess-c".to_string(),
            candidate_chosen: ArenaCandidateChoice::CustomEdit,
            proposed_text: "अन्य पाठ".to_string(),
            font_override: None,
            failure_tags: vec![],
        });
        assert!(r3.unwrap_err().to_string().contains("immutable verified_gold"));
    }

    #[test]
    fn form_schemas_crud_and_case_insensitive_sha256() {
        use akshar_pdf::{FORM_SCHEMA_VERSION, FillRect, FormFieldType, FormSchemaField};

        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("form_schemas.sqlite")).unwrap();

        let sha_lower = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let sha_upper = sha_lower.to_ascii_uppercase();

        assert!(db.list_form_schemas().unwrap().is_empty());
        assert!(db.get_form_schema(sha_lower).unwrap().is_none());
        assert!(!db.delete_form_schema(sha_lower).unwrap());

        let schema_v1 = FormSchema {
            schema_version: FORM_SCHEMA_VERSION,
            pdf_sha256: sha_upper.clone(),
            title: "Citizenship Application".to_string(),
            page_count: 2,
            fields: vec![FormSchemaField {
                id: "full_name".to_string(),
                page_number: 1,
                label: "Full Name".to_string(),
                rect: FillRect {
                    x: 100.0,
                    y: 120.0,
                    width: 200.0,
                    height: 18.0,
                },
                field_type: FormFieldType::Text,
                max_length: Some(80),
                required: true,
                font_size_pt: 10.0,
                color: "#0033CC".to_string(),
                align: Default::default(),
            }],
        };

        let summary = db.upsert_form_schema(&schema_v1).unwrap();
        assert_eq!(summary.pdf_sha256, sha_lower);
        assert_eq!(summary.title, "Citizenship Application");
        assert_eq!(summary.page_count, 2);
        assert_eq!(summary.field_count, 1);

        // Case-insensitive lookup works with both lower and upper hex.
        let fetched_upper = db.get_form_schema(&sha_upper).unwrap().unwrap();
        let fetched_lower = db.get_form_schema(sha_lower).unwrap().unwrap();
        assert_eq!(fetched_upper, fetched_lower);
        assert_eq!(fetched_lower.pdf_sha256, sha_lower);
        assert_eq!(fetched_lower.fields.len(), 1);

        // Update existing schema via upsert.
        let mut schema_v2 = schema_v1;
        schema_v2.title = "Citizenship Application (v2)".to_string();
        schema_v2.fields.push(FormSchemaField {
            id: "dob".to_string(),
            page_number: 1,
            label: "Date of Birth".to_string(),
            rect: FillRect {
                x: 100.0,
                y: 150.0,
                width: 120.0,
                height: 18.0,
            },
            field_type: FormFieldType::Date,
            max_length: None,
            required: false,
            font_size_pt: 10.0,
            color: "#0033CC".to_string(),
            align: Default::default(),
        });
        let updated = db.upsert_form_schema(&schema_v2).unwrap();
        assert_eq!(updated.pdf_sha256, sha_lower);
        assert_eq!(updated.title, "Citizenship Application (v2)");
        assert_eq!(updated.field_count, 2);

        let listed = db.list_form_schemas().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].pdf_sha256, sha_lower);
        assert_eq!(listed[0].field_count, 2);

        // Case-insensitive delete works, second delete returns false.
        assert!(db.delete_form_schema(&sha_upper).unwrap());
        assert!(!db.delete_form_schema(sha_lower).unwrap());
        assert!(db.list_form_schemas().unwrap().is_empty());
        assert!(db.get_form_schema(sha_lower).unwrap().is_none());
    }
}
