use crate::{repair::ImageIssueKind, PluginError, Result};
use base64::Engine;
use serde_json::{json, Value};
use url::Url;

fn strip_bom_and_ws(mut bytes: &[u8]) -> &[u8] {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        bytes = rest;
    }
    while let Some((&b, rest)) = bytes.split_first() {
        if b.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn starts_with_ascii_case_insensitive(haystack: &[u8], prefix: &[u8]) -> bool {
    haystack.len() >= prefix.len() && haystack[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn base_mime(content_type: &str) -> &str {
    content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
}

pub(crate) fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 26 && bytes.starts_with(b"BM") {
        return Some("image/bmp");
    }
    if bytes.len() >= 22 && bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some("image/x-icon");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        if brand == b"avif" || brand == b"avis" {
            return Some("image/avif");
        }
        if matches!(brand, b"heic" | b"heix" | b"mif1" | b"msf1") {
            return Some("image/heif");
        }
    }
    let trimmed = strip_bom_and_ws(bytes);
    if starts_with_ascii_case_insensitive(trimmed, b"<svg") {
        return Some("image/svg+xml");
    }
    if starts_with_ascii_case_insensitive(trimmed, b"<?xml") {
        let probe = &trimmed[..trimmed.len().min(512)];
        if contains_ascii_case_insensitive(probe, b"<svg") {
            return Some("image/svg+xml");
        }
    }
    None
}

pub(crate) fn looks_like_html(bytes: &[u8]) -> bool {
    let trimmed = strip_bom_and_ws(bytes);
    [
        b"<!doctype html".as_slice(),
        b"<html".as_slice(),
        b"<head".as_slice(),
        b"<body".as_slice(),
        b"<script".as_slice(),
        b"<title".as_slice(),
    ]
    .into_iter()
    .any(|prefix| starts_with_ascii_case_insensitive(trimmed, prefix))
}

pub(crate) fn is_image_mime(content_type: &str) -> bool {
    let base = base_mime(content_type);
    base.len() > 6 && base[..6].eq_ignore_ascii_case("image/")
}

pub(crate) fn is_generic_binary_mime(content_type: &str) -> bool {
    let base = base_mime(content_type);
    base.is_empty()
        || base.eq_ignore_ascii_case("application/octet-stream")
        || base.eq_ignore_ascii_case("binary/octet-stream")
}

pub(crate) fn classify_non_image(content_type: &str, bytes: &[u8]) -> Option<ImageIssueKind> {
    if sniff_image_mime(bytes).is_some() {
        return None;
    }
    let base = base_mime(content_type);
    if looks_like_html(bytes) || base.eq_ignore_ascii_case("text/html") {
        return Some(ImageIssueKind::HtmlResponse);
    }
    if is_generic_binary_mime(content_type) || base.eq_ignore_ascii_case("application/json") {
        return Some(ImageIssueKind::EncryptedOrNonImage);
    }
    None
}

pub(crate) fn is_valid_fallback_candidate(content_type: &str, bytes: &[u8]) -> bool {
    sniff_image_mime(bytes).is_some()
        || (is_image_mime(content_type) && !looks_like_html(bytes) && !bytes.is_empty())
}

pub(crate) fn decrypt_aes_cbc_image(
    transform: &Value,
    content_type: &str,
    data: Vec<u8>,
) -> Result<(Vec<u8>, String, bool)> {
    if let Some(mime) = sniff_image_mime(&data) {
        let out_ct = if is_image_mime(content_type) {
            content_type.to_owned()
        } else {
            mime.to_owned()
        };
        return Ok((data, out_ct, true));
    }
    let b64 = |field: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(transform[field].as_str().unwrap_or(""))
            .map_err(|_| PluginError::invalid("AES 资源参数需要 Base64"))
    };
    let padding = transform["padding"].as_str().unwrap_or("pkcs7");
    let plain = crate::native::aes_transform(
        &json!({ "mode": "cbc", "padding": padding }),
        b64("key")?,
        b64("iv")?,
        data,
        vec![],
        false,
    )?;
    let Some(mime) = sniff_image_mime(&plain) else {
        return Err(PluginError::new(
            "UPSTREAM_ERROR",
            "图片 AES 解密结果不是有效图片",
        ));
    };
    let out_ct = if is_image_mime(content_type) {
        content_type.to_owned()
    } else {
        mime.to_owned()
    };
    Ok((plain, out_ct, false))
}

pub(crate) fn head_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().min(16) * 2);
    for byte in bytes.iter().take(16) {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(crate) fn sanitize_url(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw.trim()) else {
        return String::new();
    };
    let had_query = url.query().is_some();
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    let mut out = url.to_string();
    if had_query {
        out.push_str("?...");
    }
    out
}
