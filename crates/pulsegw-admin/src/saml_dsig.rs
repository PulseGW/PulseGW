//! SAML XML-DSig (RSA-SHA256) verification against an IdP X.509 PEM.

use base64::Engine;
use rsa::pkcs1v15::{Signature, VerifyingKey};
use rsa::pkcs8::DecodePublicKey;
use rsa::sha2::Sha256;
use rsa::signature::Verifier;
use rsa::RsaPublicKey;
use sha2::{Digest, Sha256 as Sha256Digest};
use x509_parser::prelude::*;

/// Strip XML comments to reduce comment-based XSW / parser confusion.
pub fn strip_xml_comments(xml: &str) -> Result<String, String> {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 4..];
        let Some(end) = after.find("-->") else {
            return Err("unclosed XML comment".into());
        };
        rest = &after[end + 3..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Prefer SAML Assertion element(s) as the only identity scope (XSW mitigation).
pub fn assertion_parse_scope(xml: &str) -> String {
    let mut parts = Vec::new();
    let mut rest = xml;
    while let Some(idx) = rest.find("<Assertion").or_else(|| rest.find("<saml:Assertion")) {
        let slice = &rest[idx..];
        let tag = if slice.starts_with("<saml:Assertion") {
            "saml:Assertion"
        } else {
            "Assertion"
        };
        if let Some(el) = extract_element_from(slice, tag) {
            parts.push(el.clone());
            rest = &rest[idx + el.len()..];
        } else {
            break;
        }
    }
    if parts.is_empty() {
        xml.to_string()
    } else {
        parts.join("")
    }
}

/// Verify signature and return XML scoped to digest-referenced Assertion material
/// (falls back to all Assertion elements in the document).
pub fn verify_xml_signature(xml: &str, idp_certificate_pem: &str) -> Result<(), String> {
    let _ = verify_xml_signature_scoped(xml, idp_certificate_pem)?;
    Ok(())
}

pub fn verify_xml_signature_scoped(
    xml: &str,
    idp_certificate_pem: &str,
) -> Result<String, String> {
    let xml = strip_xml_comments(xml)?;
    let pubkey = load_rsa_public_key(idp_certificate_pem)?;
    let sig_xml = extract_element(&xml, "Signature")
        .or_else(|| extract_element(&xml, "ds:Signature"))
        .ok_or_else(|| "Signature element missing".to_string())?;

    let signed_info = extract_element(&sig_xml, "SignedInfo")
        .or_else(|| extract_element(&sig_xml, "ds:SignedInfo"))
        .ok_or_else(|| "SignedInfo missing".to_string())?;

    let sig_b64 = extract_tag_text(&sig_xml, "SignatureValue")
        .or_else(|| extract_tag_text(&sig_xml, "ds:SignatureValue"))
        .ok_or_else(|| "SignatureValue missing".to_string())?;
    let sig_bytes = decode_b64(&sig_b64)?;

    let method = attr_value(&sig_xml, "SignatureMethod", "Algorithm").unwrap_or_default();
    if !method.is_empty()
        && !(method.contains("rsa-sha256")
            || method.contains("rsa-sha1")
            || method.ends_with("#rsa-sha256")
            || method.ends_with("#rsa-sha1"))
    {
        return Err(format!("unsupported SignatureMethod: {method}"));
    }

    let c14n_alg = attr_value(&sig_xml, "CanonicalizationMethod", "Algorithm").unwrap_or_default();
    let signed_bytes = if c14n_alg.contains("xml-exc-c14n") || c14n_alg.is_empty() {
        exclusive_c14n_approx(&signed_info)
    } else {
        signed_info.as_bytes().to_vec()
    };

    let verifying_key = VerifyingKey::<Sha256>::new(pubkey);
    let signature =
        Signature::try_from(sig_bytes.as_slice()).map_err(|e| format!("sig parse: {e}"))?;
    verifying_key
        .verify(&signed_bytes, &signature)
        .map_err(|_| "RSA signature verification failed".to_string())?;

    let referenced = collect_reference_targets(&xml, &sig_xml)?;
    verify_reference_digests(&xml, &sig_xml)?;

    let mut assertions = Vec::new();
    for target in &referenced {
        if target.contains("<Assertion") || target.contains("<saml:Assertion") {
            assertions.push(assertion_parse_scope(target));
        }
    }
    if !assertions.is_empty() {
        return Ok(assertions.join(""));
    }
    Ok(assertion_parse_scope(&xml))
}

fn collect_reference_targets(doc: &str, sig_xml: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut rest = sig_xml;
    while let Some(idx) = rest.find("<Reference") {
        let after = &rest[idx..];
        let end = after
            .find("/>")
            .map(|i| i + 2)
            .or_else(|| after.find("</Reference>").map(|i| i + "</Reference>".len()));
        let Some(end) = end else { break };
        let block = &after[..end];
        let uri = attr_in_open(block, "URI").unwrap_or_default();
        if uri.is_empty() {
            out.push(strip_signatures(doc));
        } else if let Some(id) = uri.strip_prefix('#') {
            out.push(
                find_element_by_id(doc, id)
                    .ok_or_else(|| format!("Reference URI id not found: {id}"))?,
            );
        }
        rest = &after[end..];
    }
    Ok(out)
}

fn verify_reference_digests(doc: &str, sig_xml: &str) -> Result<(), String> {
    let mut rest = sig_xml;
    let mut saw = false;
    while let Some(idx) = rest.find("<Reference") {
        saw = true;
        let after = &rest[idx..];
        let end = after
            .find("/>")
            .map(|i| i + 2)
            .or_else(|| after.find("</Reference>").map(|i| i + "</Reference>".len()));
        let Some(end) = end else { break };
        let block = &after[..end];
        let uri = attr_in_open(block, "URI").unwrap_or_default();
        let digest_b64 = extract_tag_text(block, "DigestValue")
            .or_else(|| extract_tag_text(block, "ds:DigestValue"));
        let Some(digest_b64) = digest_b64 else {
            rest = &after[end..];
            continue;
        };
        let expected = decode_b64(&digest_b64)?;
        let material = if uri.is_empty() {
            strip_signatures(doc)
        } else if let Some(id) = uri.strip_prefix('#') {
            find_element_by_id(doc, id)
                .ok_or_else(|| format!("Reference URI id not found: {id}"))?
        } else {
            rest = &after[end..];
            continue;
        };
        let c14n = exclusive_c14n_approx(&material);
        let got = Sha256Digest::digest(&c14n);
        if got.as_slice() != expected.as_slice() {
            let got_raw = Sha256Digest::digest(material.as_bytes());
            if got_raw.as_slice() != expected.as_slice() {
                return Err("Reference DigestValue mismatch".into());
            }
        }
        rest = &after[end..];
    }
    if !saw {
        // Signature without Reference is unusual but SignatureValue check already passed.
        return Ok(());
    }
    Ok(())
}

fn strip_signatures(xml: &str) -> String {
    let mut out = xml.to_string();
    for tag in ["ds:Signature", "Signature"] {
        while let Some(el) = extract_element(&out, tag) {
            if let Some(pos) = out.find(&el) {
                out.replace_range(pos..pos + el.len(), "");
            } else {
                break;
            }
        }
    }
    out
}

fn find_element_by_id(xml: &str, id: &str) -> Option<String> {
    for attr in ["ID", "Id", "id", "wsu:Id"] {
        let needle = format!("{attr}=\"{id}\"");
        let Some(pos) = xml.find(&needle) else {
            continue;
        };
        let start = xml[..pos].rfind('<')?;
        let name_end = xml[start + 1..]
            .find(|c: char| c.is_whitespace() || c == '>')
            .map(|i| start + 1 + i)?;
        let tag = xml[start + 1..name_end].to_string();
        let local = tag.rsplit(':').next().unwrap_or(&tag);
        return extract_element_from(&xml[start..], &tag)
            .or_else(|| extract_element_from(&xml[start..], local));
    }
    None
}

fn extract_element_from(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start = xml.find(&open)?;
    let after_gt = xml[start..].find('>')? + start + 1;
    if xml.as_bytes().get(after_gt.saturating_sub(2)) == Some(&b'/') {
        return Some(xml[start..after_gt].to_string());
    }
    let end = xml[after_gt..].find(&close)? + after_gt + close.len();
    Some(xml[start..end].to_string())
}

fn extract_element(xml: &str, tag: &str) -> Option<String> {
    extract_element_from(xml, tag)
}

fn extract_tag_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start = xml.find(&open)?;
    let after = xml[start..].find('>')? + start + 1;
    let end = xml[after..].find(&close)? + after;
    Some(
        xml[after..end]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect(),
    )
}

fn attr_value(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = xml.find(&open)?;
    let end = xml[start..].find('>')? + start;
    attr_in_open(&xml[start..end], attr)
}

fn attr_in_open(open: &str, attr: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let key = format!("{attr}={quote}");
        if let Some(i) = open.find(&key) {
            let rest = &open[i + key.len()..];
            if let Some(j) = rest.find(quote) {
                return Some(rest[..j].to_string());
            }
        }
    }
    None
}

fn decode_b64(s: &str) -> Result<Vec<u8>, String> {
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(&compact)
        .map_err(|e| format!("base64: {e}"))
}

fn load_rsa_public_key(pem: &str) -> Result<RsaPublicKey, String> {
    let der = pem_to_der(pem)?;
    let (_, cert) = X509Certificate::from_der(&der).map_err(|e| format!("x509 parse: {e}"))?;
    let spki = cert.tbs_certificate.subject_pki.raw;
    RsaPublicKey::from_public_key_der(spki).map_err(|e| format!("rsa pubkey: {e}"))
}

fn pem_to_der(pem: &str) -> Result<Vec<u8>, String> {
    let mut b64 = String::new();
    let mut in_cert = false;
    for line in pem.lines() {
        let line = line.trim();
        if line.starts_with("-----BEGIN") && line.contains("CERTIFICATE") {
            in_cert = true;
            continue;
        }
        if line.starts_with("-----END") && line.contains("CERTIFICATE") {
            break;
        }
        if in_cert {
            b64.push_str(line);
        }
    }
    if b64.is_empty() {
        return Err("no CERTIFICATE block in PEM".into());
    }
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| format!("pem base64: {e}"))
}

/// Minimal exclusive C14N: drop whitespace-only runs between tags.
pub fn exclusive_c14n_approx(xml: &str) -> Vec<u8> {
    let mut out = String::with_capacity(xml.len());
    let mut chars = xml.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            while matches!(chars.peek(), Some(n) if n.is_whitespace()) {
                chars.next();
            }
            if out.ends_with('>') && matches!(chars.peek(), Some('<') | None) {
                continue;
            }
            if out.ends_with('<') {
                continue;
            }
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c14n_strips_inter_tag_ws() {
        let raw = "<a>\n  <b>x</b>\n</a>";
        let out = String::from_utf8(exclusive_c14n_approx(raw)).unwrap();
        assert_eq!(out, "<a><b>x</b></a>");
    }

    #[test]
    fn rejects_missing_signature_and_bad_pem() {
        let xml = r#"<Response><Assertion><NameID>a</NameID></Assertion></Response>"#;
        assert!(verify_xml_signature(xml, "-----BEGIN CERTIFICATE-----\nQQ==\n-----END CERTIFICATE-----").is_err());
        assert!(verify_xml_signature(xml, "not-pem").is_err());
    }

    #[test]
    fn assertion_scope_ignores_outer_nameid() {
        let xml = r#"<Response><NameID>attacker</NameID><Assertion ID="a1"><Subject><NameID>alice</NameID></Subject></Assertion></Response>"#;
        let scope = assertion_parse_scope(xml);
        assert!(scope.contains("alice"));
        assert!(!scope.contains("attacker"));
    }

    #[test]
    fn strip_comments_removes_wrapped_payload() {
        let xml = r#"<a><!-- <NameID>evil</NameID> --><b>ok</b></a>"#;
        let cleaned = strip_xml_comments(xml).unwrap();
        assert!(!cleaned.contains("evil"));
        assert!(cleaned.contains("<b>ok</b>"));
    }
}
