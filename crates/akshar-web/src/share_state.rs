//! CyberChef-style `#pdf=<urlencoded-url>&page=<N>&block=<M>` hash deep-link
//! parser, builder, validator, and filename helper.
//!
//! 100% pure Rust (identical on native host tests and `wasm32-unknown-unknown`).

pub const PUBLIC_PLAYGROUND_BASE_URL: &str = "https://nextdoorhacker.com/akshar/";

/// Parsed target from a CyberChef-style `#pdf=...` URL fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfShareTarget {
    pub pdf_url: String,
    pub page: Option<usize>,
    pub block: Option<usize>,
}

/// RFC 3986 percent-encoding for URI query/hash parameter values.
pub fn percent_encode_uri_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() + input.len() / 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// RFC 3986 percent-decoding for URI hash parameter values.
/// Returns `None` on malformed `%` escapes or invalid UTF-8 sequences.
pub fn percent_decode_uri_component(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = from_hex_digit(bytes[i + 1])?;
            let lo = from_hex_digit(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[inline]
fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Strictly validate that `raw` is an `http://` or `https://` URL with a non-empty host
/// and no ASCII control characters or embedded whitespace.
/// Rejects `javascript:`, `file:`, `data:`, empty strings, etc.
pub fn validate_public_pdf_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("PDF URL cannot be empty.".to_string());
    }
    if trimmed.len() > 4096 {
        return Err("PDF URL exceeds maximum supported length (4096 characters).".to_string());
    }
    if trimmed
        .bytes()
        .any(|b| b < 0x20 || b == 0x7F || b.is_ascii_whitespace())
    {
        return Err("PDF URL contains invalid control or whitespace characters.".to_string());
    }

    let (scheme_prefix, rest) = if let Some(after) = strip_prefix_ignore_ascii_case(trimmed, "https://") {
        ("https://", after)
    } else if let Some(after) = strip_prefix_ignore_ascii_case(trimmed, "http://") {
        ("http://", after)
    } else {
        return Err("PDF URL must start with http:// or https://.".to_string());
    };

    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err("PDF URL is missing a host name.".to_string());
    }
    if authority.contains('@') {
        return Err("PDF URL must not include embedded credentials.".to_string());
    }

    let host_part = if authority.starts_with('[') {
        let Some(close) = authority.find(']') else {
            return Err("PDF URL has malformed IPv6 host.".to_string());
        };
        &authority[1..close]
    } else {
        authority.split(':').next().unwrap_or("")
    };

    if host_part.is_empty() {
        return Err("PDF URL is missing a valid host.".to_string());
    }
    if host_part
        .bytes()
        .any(|b| !b.is_ascii_alphanumeric() && !matches!(b, b'-' | b'.' | b':'))
    {
        return Err("PDF URL host contains invalid characters.".to_string());
    }

    Ok(format!("{scheme_prefix}{rest}"))
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Extract the display host (e.g. `www.moljpa.gov.np`) from a validated `http(s)://` URL.
pub fn extract_url_host(url: &str) -> Option<String> {
    let valid = validate_public_pdf_url(url).ok()?;
    let rest = valid
        .strip_prefix("https://")
        .or_else(|| valid.strip_prefix("http://"))?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host = if authority.starts_with('[') {
        let close = authority.find(']')?;
        &authority[..=close]
    } else {
        authority.split(':').next()?
    };
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

/// Derive a clean `.pdf` filename from a URL path, falling back to `"document.pdf"`.
#[cfg_attr(not(feature = "static-wasm"), allow(dead_code))]
pub fn derive_filename_from_url(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = strip_prefix_ignore_ascii_case(trimmed, "https://")
        .or_else(|| strip_prefix_ignore_ascii_case(trimmed, "http://"))
        .unwrap_or(trimmed);
    let path_only = without_scheme
        .split(['?', '#'])
        .next()
        .unwrap_or("");
    let Some(slash_idx) = path_only.find('/') else {
        return "document.pdf".to_string();
    };
    let path = &path_only[slash_idx + 1..];
    let last_seg = path
        .split('/')
        .rfind(|seg| !seg.trim().is_empty())
        .unwrap_or("");
    if last_seg.is_empty() {
        return "document.pdf".to_string();
    }
    let decoded = percent_decode_uri_component(last_seg).unwrap_or_else(|| last_seg.to_string());
    let cleaned: String = decoded
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '/' | '\\' | '\0'))
        .collect();
    let cleaned = cleaned.trim().trim_matches('.');
    if cleaned.is_empty() {
        return "document.pdf".to_string();
    }
    if cleaned.to_ascii_lowercase().ends_with(".pdf") {
        cleaned.to_string()
    } else {
        format!("{cleaned}.pdf")
    }
}

/// Parse a CyberChef-style URL hash such as:
/// - `#pdf=https%3A%2F%2Fwww.moljpa.gov.np%2Fpublic%2Fuploads%2Fd869b9f2.pdf`
/// - `#pdf=https%3A%2F%2F...&page=89`
/// - `#pdf=https%3A%2F%2F...&page=2&block=5`
pub fn parse_share_hash(hash: &str) -> Option<PdfShareTarget> {
    let stripped = hash.trim().trim_start_matches('#').trim_start_matches('?');
    if stripped.is_empty() {
        return None;
    }

    let mut pdf_raw: Option<String> = None;
    let mut page: Option<usize> = None;
    let mut block: Option<usize> = None;

    for pair in stripped.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((key, val)) = pair.split_once('=') else {
            continue;
        };
        match key {
            "pdf" => {
                let decoded = percent_decode_uri_component(val)?;
                pdf_raw = Some(decoded);
            }
            "page" => {
                if let Ok(n) = val.parse::<usize>()
                    && n >= 1
                {
                    page = Some(n);
                }
            }
            "block" => {
                if let Ok(n) = val.parse::<usize>()
                    && n >= 1
                {
                    block = Some(n);
                }
            }
            _ => {}
        }
    }

    let raw_url = pdf_raw?;
    let valid_url = validate_public_pdf_url(&raw_url).ok()?;
    Some(PdfShareTarget {
        pdf_url: valid_url,
        page,
        block,
    })
}

/// Build a CyberChef-style URL fragment `#pdf=<urlencoded-url>[&page=N][&block=M]`.
pub fn build_share_hash(pdf_url: &str, page: Option<usize>, block: Option<usize>) -> String {
    let mut hash = format!("#pdf={}", percent_encode_uri_component(pdf_url.trim()));
    if let Some(p) = page
        && p >= 1
    {
        hash.push_str(&format!("&page={p}"));
    }
    if let Some(b) = block
        && b >= 1
    {
        hash.push_str(&format!("&block={b}"));
    }
    hash
}

/// Build a complete shareable URL combining a base URL (e.g. `https://nextdoorhacker.com/akshar/`)
/// with the CyberChef-style `#pdf=...` fragment.
pub fn build_share_url(
    base_url: &str,
    pdf_url: &str,
    page: Option<usize>,
    block: Option<usize>,
) -> String {
    let base = base_url.split('#').next().unwrap_or(base_url).trim();
    let hash = build_share_hash(pdf_url, page, block);
    format!("{base}{hash}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cyberchef_hash_with_optional_page_and_block() {
        let raw = "#pdf=https%3A%2F%2Fwww.moljpa.gov.np%2Fpublic%2Fuploads%2Fd869b9f2-3bca-429a-a795-478b4fc02d2c.pdf";
        let parsed = parse_share_hash(raw).expect("valid share hash");
        assert_eq!(
            parsed.pdf_url,
            "https://www.moljpa.gov.np/public/uploads/d869b9f2-3bca-429a-a795-478b4fc02d2c.pdf"
        );
        assert_eq!(parsed.page, None);
        assert_eq!(parsed.block, None);

        let with_page = format!("{raw}&page=89");
        let parsed_page = parse_share_hash(&with_page).expect("valid page hash");
        assert_eq!(parsed_page.page, Some(89));
        assert_eq!(parsed_page.block, None);

        let with_block = format!("{raw}&page=2&block=5");
        let parsed_block = parse_share_hash(&with_block).expect("valid block hash");
        assert_eq!(parsed_block.page, Some(2));
        assert_eq!(parsed_block.block, Some(5));
    }

    #[test]
    fn roundtrips_build_and_parse_with_query_params() {
        let url = "https://example.gov.np/docs/Nepal%20Act%20(2081).pdf?id=42&lang=ne";
        let hash = build_share_hash(url, Some(14), Some(3));
        assert!(hash.starts_with("#pdf=https%3A%2F%2F"));
        assert!(hash.contains("&page=14"));
        assert!(hash.contains("&block=3"));

        let parsed = parse_share_hash(&hash).expect("roundtrip parse");
        assert_eq!(parsed.pdf_url, url);
        assert_eq!(parsed.page, Some(14));
        assert_eq!(parsed.block, Some(3));

        let full = build_share_url(PUBLIC_PLAYGROUND_BASE_URL, url, Some(14), None);
        assert!(full.starts_with("https://nextdoorhacker.com/akshar/#pdf="));
        assert!(full.ends_with("&page=14"));
    }

    #[test]
    fn rejects_dangerous_and_malformed_urls() {
        for bad in [
            "",
            "   ",
            "javascript:alert(1)",
            "JAVASCRIPT:alert(1)",
            "file:///etc/passwd",
            "data:application/pdf;base64,JVBERi0=",
            "ftp://example.com/a.pdf",
            "https:///missing-host.pdf",
            "https://user:pass@example.com/a.pdf",
            "https://example.com/a\r\nb.pdf",
            "https://example.com/has space.pdf",
        ] {
            assert!(
                validate_public_pdf_url(bad).is_err(),
                "expected URL `{bad}` to be rejected"
            );
            let hash = build_share_hash(bad, Some(1), None);
            assert!(
                parse_share_hash(&hash).is_none(),
                "expected hash for `{bad}` to return None"
            );
        }

        // Malformed percent encoding
        assert!(parse_share_hash("#pdf=https%3A%2F%2Fexample.com%2").is_none());
        assert!(parse_share_hash("#pdf=https%ZZexample.com").is_none());
        assert!(parse_share_hash("#page=2").is_none());
    }

    #[test]
    fn derives_clean_filenames_and_hosts_from_urls() {
        assert_eq!(
            derive_filename_from_url(
                "https://www.moljpa.gov.np/public/uploads/d869b9f2-3bca-429a-a795-478b4fc02d2c.pdf"
            ),
            "d869b9f2-3bca-429a-a795-478b4fc02d2c.pdf"
        );
        assert_eq!(
            derive_filename_from_url("https://example.org/files/Nepal%20Gazette.pdf?download=1#top"),
            "Nepal Gazette.pdf"
        );
        assert_eq!(
            derive_filename_from_url("https://example.org/download/act-2081"),
            "act-2081.pdf"
        );
        assert_eq!(
            derive_filename_from_url("https://example.org/"),
            "document.pdf"
        );
        assert_eq!(
            derive_filename_from_url("https://example.org"),
            "document.pdf"
        );

        assert_eq!(
            extract_url_host("https://www.moljpa.gov.np/public/uploads/act.pdf"),
            Some("www.moljpa.gov.np".to_string())
        );
        assert_eq!(
            extract_url_host("http://docs.example.org:8080/a.pdf"),
            Some("docs.example.org".to_string())
        );
    }
}
