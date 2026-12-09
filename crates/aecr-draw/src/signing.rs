//! Detached ASN.1 DER CMS/PKCS#7 digital signing and tamper verification for ISO 19005-2 PDF/A-2b.
//!
//! Integrates directly with [`crate::export_pdf_a::to_pdf_a2b`] signature placeholders using an
//! external signer trait compatible with PKCS#11 HSM tokens and zero C/OpenSSL dependencies.

use aecr_pig::{ContentHash, Sha256Hasher};
use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::export_pdf_a::{compute_pdf_byterange_sha256, embed_signature_contents};

const TAG_INTEGER: u8 = 0x02;
const TAG_OCTET_STRING: u8 = 0x04;
const TAG_NULL: u8 = 0x05;
const TAG_OID: u8 = 0x06;
const TAG_UTF8_STRING: u8 = 0x0C;
const TAG_GENERALIZED_TIME: u8 = 0x18;
const TAG_SEQUENCE: u8 = 0x30;
const TAG_SET: u8 = 0x31;
const TAG_CONTEXT_0_CONSTRUCTED: u8 = 0xA0;

// RFC 5652 / PKCS#7 / SHA-256 / X.520 DER-encoded OID value bodies.
const OID_SIGNED_DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x02];
const OID_DATA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x01];
const OID_SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const OID_SHA256_WITH_RSA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x0B];
const OID_CONTENT_TYPE: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x03];
const OID_MESSAGE_DIGEST: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x04];
const OID_SIGNING_TIME: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x09, 0x05];
const OID_COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];

/// External cryptographic signer abstraction for HSM, PKCS#11, KMS, or software tokens.
pub trait ExternalSigner {
    /// Returns the signer Common Name (`CN`) embedded in the CMS `SignerInfo` issuer field.
    fn signer_cn(&self) -> &str;

    /// Signs a 32-byte SHA-256 `/ByteRange` digest and returns the raw signature bytes.
    fn sign_sha256(&self, digest: &[u8; 32]) -> Result<Vec<u8>, DrawError>;
}

/// Deterministic pure-Rust RFC 2104 HMAC-SHA256 test signer backed by [`Sha256Hasher`].
///
/// Intended for deterministic integration tests and offline verification harnesses without
/// external cryptographic or C/OpenSSL dependencies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HmacSha256TestSigner {
    cn: String,
    key: Vec<u8>,
}

impl HmacSha256TestSigner {
    /// Creates a deterministic test signer with Common Name `cn` and non-empty secret `key`.
    pub fn new(cn: impl Into<String>, key: impl Into<Vec<u8>>) -> Result<Self, DrawError> {
        let cn = cn.into();
        let key = key.into();
        if cn.trim().is_empty() {
            return Err(DrawError::Export(
                "signer Common Name (CN) must not be empty".to_owned(),
            ));
        }
        if key.is_empty() {
            return Err(DrawError::Export(
                "HMAC test signer key must not be empty".to_owned(),
            ));
        }
        Ok(Self { cn, key })
    }

    /// Verifies `signature` against `digest` using constant-time byte comparison.
    pub fn verify_digest(&self, digest: &[u8; 32], signature: &[u8]) -> bool {
        let expected = hmac_sha256(&self.key, digest);
        if signature.len() != expected.len() {
            return false;
        }
        let mut diff = 0_u8;
        for (&a, &b) in expected.iter().zip(signature.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl ExternalSigner for HmacSha256TestSigner {
    fn signer_cn(&self) -> &str {
        &self.cn
    }

    fn sign_sha256(&self, digest: &[u8; 32]) -> Result<Vec<u8>, DrawError> {
        Ok(hmac_sha256(&self.key, digest).to_vec())
    }
}

/// Verification report returned by [`verify_pdf_a2b_signature`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureVerification {
    /// `true` iff both `/ByteRange` SHA-256 integrity and external signature verification passed.
    pub valid: bool,
    /// Parsed PDF `/ByteRange [off0, len0, off1, len1]`.
    pub byte_range: [usize; 4],
    /// Recomputed SHA-256 digest of the PDF `/ByteRange` slices.
    pub computed_sha256: ContentHash,
    /// 32-byte `messageDigest` attribute extracted from the CMS `SignedData` envelope.
    pub embedded_message_digest: [u8; 32],
    /// `true` iff `computed_sha256` matches `embedded_message_digest`.
    pub digest_matches: bool,
    /// `true` iff the caller's cryptographic `verify_fn` accepted the signature over `computed_sha256`.
    pub signature_valid: bool,
    /// Signer Common Name (`CN`) extracted from the CMS `SignerInfo`.
    pub signer_cn: String,
    /// Optional UTC signing timestamp extracted from the CMS `signingTime` attribute.
    pub signing_time_utc: Option<String>,
    /// Exact DER-encoded CMS `ContentInfo` length in bytes inside `/Contents`.
    pub cms_der_len: usize,
}

/// Signs a PDF/A-2b document containing a `/ByteRange` + `/Contents <...>` signature placeholder
/// by embedding a detached ASN.1 DER CMS/PKCS#7 `SignedData` envelope.
pub fn sign_pdf_a2b_detached(
    pdf_bytes: &[u8],
    signer: &dyn ExternalSigner,
    signing_time_utc: &str,
) -> Result<Vec<u8>, DrawError> {
    let cn = signer.signer_cn().trim();
    if cn.is_empty() {
        return Err(DrawError::Export(
            "ExternalSigner::signer_cn must not be empty".to_owned(),
        ));
    }
    let normalized_time = normalize_generalized_time(signing_time_utc)?;

    let mut out = pdf_bytes.to_vec();
    let slot = locate_signature_slot(&out)?;
    let byte_range = [
        0,
        slot.contents_lt,
        slot.contents_gt_end,
        out.len() - slot.contents_gt_end,
    ];

    let br_str = format!(
        "{} {} {} {}",
        byte_range[0], byte_range[1], byte_range[2], byte_range[3]
    );
    let br_cap = slot.br_inner_end.saturating_sub(slot.br_inner_start);
    if br_str.len() > br_cap {
        return Err(DrawError::Export(format!(
            "PDF /ByteRange string ({} bytes) exceeds placeholder width ({br_cap} bytes)",
            br_str.len()
        )));
    }
    out[slot.br_inner_start..slot.br_inner_end].fill(b' ');
    out[slot.br_inner_start..slot.br_inner_start + br_str.len()].copy_from_slice(br_str.as_bytes());

    let digest = compute_pdf_byterange_sha256(&out, byte_range)?;
    let raw_signature = signer.sign_sha256(digest.as_bytes())?;
    if raw_signature.is_empty() {
        return Err(DrawError::Export(
            "ExternalSigner::sign_sha256 returned an empty signature".to_owned(),
        ));
    }

    let der_cms =
        encode_cms_signed_data_der(cn, digest.as_bytes(), &normalized_time, &raw_signature);
    embed_signature_contents(&mut out, byte_range, &der_cms)?;
    Ok(out)
}

/// Verifies a detached CMS/PKCS#7 signature embedded in `signed_pdf`.
///
/// Checks exact `/ByteRange` whole-file coverage, recomputes the SHA-256 digest over the signed
/// byte slices, parses the DER CMS `SignedData` envelope from `/Contents <...>`, checks that
/// `messageDigest` matches, and invokes `verify_fn(&computed_sha256, &signature_bytes)`.
pub fn verify_pdf_a2b_signature(
    signed_pdf: &[u8],
    verify_fn: impl Fn(&[u8; 32], &[u8]) -> bool,
) -> Result<SignatureVerification, DrawError> {
    let slot = locate_signature_slot(signed_pdf)?;
    let br_text = std::str::from_utf8(&signed_pdf[slot.br_inner_start..slot.br_inner_end])
        .map_err(|e| DrawError::Export(format!("invalid UTF-8 in PDF /ByteRange: {e}")))?;
    let byte_range = parse_byte_range(br_text)?;

    if byte_range[0] != 0
        || byte_range[1] != slot.contents_lt
        || byte_range[2] != slot.contents_gt_end
        || byte_range[2].checked_add(byte_range[3]) != Some(signed_pdf.len())
    {
        return Err(DrawError::Export(format!(
            "PDF /ByteRange {byte_range:?} does not cover full document around /Contents"
        )));
    }

    let computed_sha256 = compute_pdf_byterange_sha256(signed_pdf, byte_range)?;
    let hex_slice = &signed_pdf[slot.contents_lt + 1..slot.contents_gt_end - 1];
    let raw_contents = decode_hex_bytes(hex_slice)?;

    let (outer_tag, outer_val_start, outer_val_len) = parse_der_header(&raw_contents, 0)?;
    if outer_tag != TAG_SEQUENCE {
        return Err(DrawError::Export(format!(
            "CMS ContentInfo must start with SEQUENCE (0x30), got 0x{outer_tag:02X}"
        )));
    }
    let cms_der_len = outer_val_start
        .checked_add(outer_val_len)
        .ok_or_else(|| DrawError::Export("CMS DER length overflow".to_owned()))?;
    if cms_der_len > raw_contents.len() {
        return Err(DrawError::Export(
            "CMS DER ContentInfo truncated inside /Contents".to_owned(),
        ));
    }
    if raw_contents[cms_der_len..].iter().any(|&b| b != 0) {
        return Err(DrawError::Export(
            "non-zero trailing bytes found after DER CMS envelope in /Contents".to_owned(),
        ));
    }

    let parsed = parse_cms_signed_data_der(&raw_contents[..cms_der_len])?;
    let digest_matches = computed_sha256.as_bytes() == &parsed.message_digest;
    let signature_valid = verify_fn(computed_sha256.as_bytes(), &parsed.signature);

    Ok(SignatureVerification {
        valid: digest_matches && signature_valid,
        byte_range,
        computed_sha256,
        embedded_message_digest: parsed.message_digest,
        digest_matches,
        signature_valid,
        signer_cn: parsed.signer_cn,
        signing_time_utc: parsed.signing_time_utc,
        cms_der_len,
    })
}

struct SignatureSlot {
    br_inner_start: usize,
    br_inner_end: usize,
    contents_lt: usize,
    contents_gt_end: usize,
}

fn locate_signature_slot(pdf: &[u8]) -> Result<SignatureSlot, DrawError> {
    let br_needle = b"/ByteRange";
    let br_pos = find_subslice(pdf, br_needle).ok_or_else(|| {
        DrawError::Export("PDF does not contain a /ByteRange signature dictionary".to_owned())
    })?;
    let mut cursor = br_pos + br_needle.len();
    cursor = skip_pdf_ws(pdf, cursor);
    if pdf.get(cursor) != Some(&b'[') {
        return Err(DrawError::Export(
            "expected '[' after /ByteRange in PDF signature dictionary".to_owned(),
        ));
    }
    let br_inner_start = cursor + 1;
    let br_close_rel = pdf[br_inner_start..]
        .iter()
        .position(|&b| b == b']')
        .ok_or_else(|| DrawError::Export("unterminated /ByteRange '[' array in PDF".to_owned()))?;
    let br_inner_end = br_inner_start + br_close_rel;

    let contents_needle = b"/Contents";
    let after_br = br_inner_end + 1;
    let contents_rel = find_subslice(&pdf[after_br..], contents_needle).ok_or_else(|| {
        DrawError::Export("PDF signature dictionary missing /Contents entry".to_owned())
    })?;
    let mut c_cursor = after_br + contents_rel + contents_needle.len();
    c_cursor = skip_pdf_ws(pdf, c_cursor);
    if pdf.get(c_cursor) != Some(&b'<') {
        return Err(DrawError::Export(
            "expected '<' hex string delimiter after /Contents".to_owned(),
        ));
    }
    let contents_lt = c_cursor;
    let gt_rel = pdf[contents_lt + 1..]
        .iter()
        .position(|&b| b == b'>')
        .ok_or_else(|| {
            DrawError::Export("unterminated /Contents '<...>' hex string in PDF".to_owned())
        })?;
    let contents_gt_end = contents_lt + 1 + gt_rel + 1;

    Ok(SignatureSlot {
        br_inner_start,
        br_inner_end,
        contents_lt,
        contents_gt_end,
    })
}

fn parse_byte_range(text: &str) -> Result<[usize; 4], DrawError> {
    let mut nums = [0_usize; 4];
    let mut count = 0_usize;
    for tok in text.split_ascii_whitespace() {
        if count >= 4 {
            return Err(DrawError::Export(format!(
                "expected exactly 4 integers in /ByteRange, got extra token '{tok}'"
            )));
        }
        nums[count] = tok.parse::<usize>().map_err(|e| {
            DrawError::Export(format!("invalid integer '{tok}' in /ByteRange: {e}"))
        })?;
        count += 1;
    }
    if count != 4 {
        return Err(DrawError::Export(format!(
            "expected 4 integers in /ByteRange, found {count}"
        )));
    }
    Ok(nums)
}

fn normalize_generalized_time(raw: &str) -> Result<String, DrawError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DrawError::Export(
            "signing_time_utc must not be empty".to_owned(),
        ));
    }
    // Accept either ISO-8601 "YYYY-MM-DDTHH:MM:SSZ" or ASN.1 GeneralizedTime "YYYYMMDDHHMMSSZ".
    let digits_only: String = trimmed
        .bytes()
        .filter(|b| b.is_ascii_digit())
        .map(char::from)
        .collect();
    if digits_only.len() == 14 && trimmed.ends_with('Z') {
        return Ok(format!("{digits_only}Z"));
    }
    if trimmed.is_ascii() {
        Ok(trimmed.to_owned())
    } else {
        Err(DrawError::Export(
            "signing_time_utc must be ASCII UTC timestamp".to_owned(),
        ))
    }
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut key_block = [0_u8; 64];
    if key.len() > 64 {
        let hashed = Sha256Hasher::digest(key);
        key_block[..32].copy_from_slice(hashed.as_bytes());
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36_u8; 64];
    let mut opad = [0x5C_u8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256Hasher::new();
    inner.update(&ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256Hasher::new();
    outer.update(&opad);
    outer.update(inner_hash.as_bytes());
    *outer.finalize().as_bytes()
}

fn encode_cms_signed_data_der(
    signer_cn: &str,
    message_digest: &[u8; 32],
    signing_time_utc: &str,
    signature_bytes: &[u8],
) -> Vec<u8> {
    let sha256_alg = der_alg_id(OID_SHA256);
    let digest_algorithms = der_tlv(TAG_SET, &sha256_alg);
    let encap_content_info = der_tlv(TAG_SEQUENCE, &der_tlv(TAG_OID, OID_DATA));

    // Issuer Name: SEQUENCE { SET { SEQUENCE { OID(CN), UTF8String(cn) } } }
    let mut atv = Vec::new();
    atv.extend_from_slice(&der_tlv(TAG_OID, OID_COMMON_NAME));
    atv.extend_from_slice(&der_tlv(TAG_UTF8_STRING, signer_cn.as_bytes()));
    let rdn = der_tlv(TAG_SET, &der_tlv(TAG_SEQUENCE, &atv));
    let issuer = der_tlv(TAG_SEQUENCE, &rdn);

    // Deterministic positive serial number derived from signer CN.
    let cn_hash = Sha256Hasher::digest(signer_cn.as_bytes());
    let mut serial = [0_u8; 8];
    serial.copy_from_slice(&cn_hash.as_bytes()[..8]);
    serial[0] &= 0x7F;
    if serial[0] == 0 {
        serial[0] = 0x01;
    }
    let mut sid_body = Vec::new();
    sid_body.extend_from_slice(&issuer);
    sid_body.extend_from_slice(&der_tlv(TAG_INTEGER, &serial));
    let sid = der_tlv(TAG_SEQUENCE, &sid_body);

    // signedAttrs [0] IMPLICIT SET OF Attribute: contentType, messageDigest, signingTime
    let attr_ct = der_attribute(OID_CONTENT_TYPE, &der_tlv(TAG_OID, OID_DATA));
    let attr_md = der_attribute(
        OID_MESSAGE_DIGEST,
        &der_tlv(TAG_OCTET_STRING, message_digest),
    );
    let attr_st = der_attribute(
        OID_SIGNING_TIME,
        &der_tlv(TAG_GENERALIZED_TIME, signing_time_utc.as_bytes()),
    );
    let mut signed_attrs_body = Vec::new();
    signed_attrs_body.extend_from_slice(&attr_ct);
    signed_attrs_body.extend_from_slice(&attr_md);
    signed_attrs_body.extend_from_slice(&attr_st);
    let signed_attrs = der_tlv(TAG_CONTEXT_0_CONSTRUCTED, &signed_attrs_body);

    let sig_alg = der_alg_id(OID_SHA256_WITH_RSA);
    let sig_octet = der_tlv(TAG_OCTET_STRING, signature_bytes);

    let mut signer_info_body = Vec::new();
    signer_info_body.extend_from_slice(&der_tlv(TAG_INTEGER, &[1]));
    signer_info_body.extend_from_slice(&sid);
    signer_info_body.extend_from_slice(&sha256_alg);
    signer_info_body.extend_from_slice(&signed_attrs);
    signer_info_body.extend_from_slice(&sig_alg);
    signer_info_body.extend_from_slice(&sig_octet);
    let signer_infos = der_tlv(TAG_SET, &der_tlv(TAG_SEQUENCE, &signer_info_body));

    let mut signed_data_body = Vec::new();
    signed_data_body.extend_from_slice(&der_tlv(TAG_INTEGER, &[1]));
    signed_data_body.extend_from_slice(&digest_algorithms);
    signed_data_body.extend_from_slice(&encap_content_info);
    signed_data_body.extend_from_slice(&signer_infos);
    let signed_data = der_tlv(TAG_SEQUENCE, &signed_data_body);

    let mut content_info_body = Vec::new();
    content_info_body.extend_from_slice(&der_tlv(TAG_OID, OID_SIGNED_DATA));
    content_info_body.extend_from_slice(&der_tlv(TAG_CONTEXT_0_CONSTRUCTED, &signed_data));
    der_tlv(TAG_SEQUENCE, &content_info_body)
}

fn der_alg_id(oid: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&der_tlv(TAG_OID, oid));
    body.extend_from_slice(&der_tlv(TAG_NULL, &[]));
    der_tlv(TAG_SEQUENCE, &body)
}

fn der_attribute(oid: &[u8], value_der: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&der_tlv(TAG_OID, oid));
    body.extend_from_slice(&der_tlv(TAG_SET, value_der));
    der_tlv(TAG_SEQUENCE, &body)
}

fn der_tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let len = value.len();
    let mut out = Vec::with_capacity(len + 6);
    out.push(tag);
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xFFFF {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xFF) as u8);
    } else {
        out.push(0x83);
        out.push(((len >> 16) & 0xFF) as u8);
        out.push(((len >> 8) & 0xFF) as u8);
        out.push((len & 0xFF) as u8);
    }
    out.extend_from_slice(value);
    out
}

struct ParsedCms {
    signer_cn: String,
    message_digest: [u8; 32],
    signing_time_utc: Option<String>,
    signature: Vec<u8>,
}

fn parse_cms_signed_data_der(der: &[u8]) -> Result<ParsedCms, DrawError> {
    let ci_body = expect_der_tag(der, 0, TAG_SEQUENCE)?;
    let (oid_val, pos) = read_der_element(ci_body.0, 0, TAG_OID)?;
    if oid_val != OID_SIGNED_DATA {
        return Err(DrawError::Export(
            "CMS ContentInfo OID is not id-signedData".to_owned(),
        ));
    }
    let (ctx0, _) = read_der_element(ci_body.0, pos, TAG_CONTEXT_0_CONSTRUCTED)?;
    let (sd_body, _) = read_der_element(ctx0, 0, TAG_SEQUENCE)?;

    // SignedData: version, digestAlgorithms, encapContentInfo, [optional certs/crls], signerInfos
    let (_, mut sd_pos) = read_der_element(sd_body, 0, TAG_INTEGER)?;
    let (_, next_pos) = read_der_element(sd_body, sd_pos, TAG_SET)?;
    sd_pos = next_pos;
    let (_, next_pos) = read_der_element(sd_body, sd_pos, TAG_SEQUENCE)?;
    sd_pos = next_pos;

    // Skip optional [0] certificates and [1] crls if present.
    while sd_pos < sd_body.len() {
        let (tag, val_start, val_len) = parse_der_header(sd_body, sd_pos)?;
        if tag == TAG_SET {
            break;
        }
        sd_pos = val_start + val_len;
    }

    let (signer_infos_body, _) = read_der_element(sd_body, sd_pos, TAG_SET)?;
    let (si_body, _) = read_der_element(signer_infos_body, 0, TAG_SEQUENCE)?;

    // SignerInfo: version, sid, digestAlgorithm, signedAttrs [0], signatureAlgorithm, signature
    let (_, mut si_pos) = read_der_element(si_body, 0, TAG_INTEGER)?;
    let (sid_body, next_pos) = read_der_element(si_body, si_pos, TAG_SEQUENCE)?;
    si_pos = next_pos;
    let signer_cn = extract_cn_from_sid(sid_body)?;

    let (_, next_pos) = read_der_element(si_body, si_pos, TAG_SEQUENCE)?; // digestAlgorithm
    si_pos = next_pos;

    let (signed_attrs_body, next_pos) =
        read_der_element(si_body, si_pos, TAG_CONTEXT_0_CONSTRUCTED)?;
    si_pos = next_pos;

    let mut message_digest: Option<[u8; 32]> = None;
    let mut signing_time_utc: Option<String> = None;
    let mut attr_pos = 0;
    while attr_pos < signed_attrs_body.len() {
        let (attr_body, next_attr) = read_der_element(signed_attrs_body, attr_pos, TAG_SEQUENCE)?;
        attr_pos = next_attr;
        let (attr_oid, v_pos) = read_der_element(attr_body, 0, TAG_OID)?;
        let (attr_set, _) = read_der_element(attr_body, v_pos, TAG_SET)?;
        if attr_oid == OID_MESSAGE_DIGEST {
            let (md_bytes, _) = read_der_element(attr_set, 0, TAG_OCTET_STRING)?;
            if md_bytes.len() != 32 {
                return Err(DrawError::Export(format!(
                    "CMS messageDigest must be 32 bytes, got {}",
                    md_bytes.len()
                )));
            }
            let mut arr = [0_u8; 32];
            arr.copy_from_slice(md_bytes);
            message_digest = Some(arr);
        } else if attr_oid == OID_SIGNING_TIME {
            let (tag, val_start, val_len) = parse_der_header(attr_set, 0)?;
            if tag == TAG_GENERALIZED_TIME || tag == 0x17 || tag == TAG_UTF8_STRING {
                let raw = &attr_set[val_start..val_start + val_len];
                if let Ok(s) = std::str::from_utf8(raw) {
                    signing_time_utc = Some(s.to_owned());
                }
            }
        }
    }

    let message_digest = message_digest.ok_or_else(|| {
        DrawError::Export("CMS SignerInfo missing required messageDigest attribute".to_owned())
    })?;

    let (_, next_pos) = read_der_element(si_body, si_pos, TAG_SEQUENCE)?; // signatureAlgorithm
    si_pos = next_pos;
    let (sig_bytes, _) = read_der_element(si_body, si_pos, TAG_OCTET_STRING)?;

    Ok(ParsedCms {
        signer_cn,
        message_digest,
        signing_time_utc,
        signature: sig_bytes.to_vec(),
    })
}

fn extract_cn_from_sid(sid_body: &[u8]) -> Result<String, DrawError> {
    let (issuer_body, _) = read_der_element(sid_body, 0, TAG_SEQUENCE)?;
    let mut pos = 0;
    while pos < issuer_body.len() {
        let (rdn_body, next_pos) = read_der_element(issuer_body, pos, TAG_SET)?;
        pos = next_pos;
        let (atv_body, _) = read_der_element(rdn_body, 0, TAG_SEQUENCE)?;
        let (oid, val_pos) = read_der_element(atv_body, 0, TAG_OID)?;
        if oid == OID_COMMON_NAME {
            let (_tag, vs, vl) = parse_der_header(atv_body, val_pos)?;
            let text = std::str::from_utf8(&atv_body[vs..vs + vl])
                .map_err(|e| DrawError::Export(format!("invalid UTF-8 in signer CN: {e}")))?;
            return Ok(text.to_owned());
        }
    }
    Err(DrawError::Export(
        "CMS SignerInfo issuer missing Common Name (CN)".to_owned(),
    ))
}

fn expect_der_tag(
    buf: &[u8],
    offset: usize,
    expected_tag: u8,
) -> Result<(&[u8], usize), DrawError> {
    read_der_element(buf, offset, expected_tag)
}

fn read_der_element(
    buf: &[u8],
    offset: usize,
    expected_tag: u8,
) -> Result<(&[u8], usize), DrawError> {
    let (tag, val_start, val_len) = parse_der_header(buf, offset)?;
    if tag != expected_tag {
        return Err(DrawError::Export(format!(
            "DER tag mismatch at offset {offset}: expected 0x{expected_tag:02X}, got 0x{tag:02X}"
        )));
    }
    let end = val_start
        .checked_add(val_len)
        .ok_or_else(|| DrawError::Export("DER element length overflow".to_owned()))?;
    let slice = buf.get(val_start..end).ok_or_else(|| {
        DrawError::Export(format!(
            "DER element truncated at offset {offset} (need {end}, have {})",
            buf.len()
        ))
    })?;
    Ok((slice, end))
}

fn parse_der_header(buf: &[u8], offset: usize) -> Result<(u8, usize, usize), DrawError> {
    let &tag = buf
        .get(offset)
        .ok_or_else(|| DrawError::Export(format!("unexpected EOF reading DER tag at {offset}")))?;
    let &len_byte = buf.get(offset + 1).ok_or_else(|| {
        DrawError::Export(format!(
            "unexpected EOF reading DER length at {}",
            offset + 1
        ))
    })?;
    if len_byte < 0x80 {
        return Ok((tag, offset + 2, usize::from(len_byte)));
    }
    let count = usize::from(len_byte & 0x7F);
    if count == 0 || count > 4 {
        return Err(DrawError::Export(format!(
            "unsupported DER length octet count {count} at offset {offset}"
        )));
    }
    let len_slice = buf
        .get(offset + 2..offset + 2 + count)
        .ok_or_else(|| DrawError::Export("truncated multi-byte DER length".to_owned()))?;
    let mut len = 0_usize;
    for &b in len_slice {
        len = (len << 8) | usize::from(b);
    }
    Ok((tag, offset + 2 + count, len))
}

fn decode_hex_bytes(hex: &[u8]) -> Result<Vec<u8>, DrawError> {
    if !hex.len().is_multiple_of(2) {
        return Err(DrawError::Export(
            "PDF /Contents hex payload has odd byte length".to_owned(),
        ));
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for &[hi_ch, lo_ch] in hex.as_chunks::<2>().0 {
        let hi = decode_hex_nibble(hi_ch)?;
        let lo = decode_hex_nibble(lo_ch)?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn decode_hex_nibble(b: u8) -> Result<u8, DrawError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(DrawError::Export(format!(
            "invalid hex character 0x{b:02X} in PDF /Contents"
        ))),
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn skip_pdf_ws(buf: &[u8], mut idx: usize) -> usize {
    while let Some(&b) = buf.get(idx) {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            idx += 1;
        } else {
            break;
        }
    }
    idx
}

#[cfg(test)]
mod tests {
    use super::{HmacSha256TestSigner, sign_pdf_a2b_detached, verify_pdf_a2b_signature};
    use crate::error::DrawError;
    use crate::export_pdf_a::{PdfA2bOptions, to_pdf_a2b};
    use crate::layers::DrawingLayer;
    use crate::paper::{PaperOrientation, PaperSize, SheetPrimitive, TitleBlockSpec};
    use crate::sheet::EvaluatedSheet;
    use aecr_pig::RevisionId;

    fn sample_sheet() -> EvaluatedSheet {
        EvaluatedSheet {
            paper: PaperSize::IsoA3,
            orientation: PaperOrientation::Landscape,
            width_mm: 420.0,
            height_mm: 297.0,
            title_block: TitleBlockSpec {
                project_title: "Civic Tower".to_owned(),
                drawing_title: "Level 01 Structural Framing Plan".to_owned(),
                drawing_no: "S-101".to_owned(),
                revision: "P01".to_owned(),
                authority: "City Building Authority".to_owned(),
                designer_name: "Ir. Farhan".to_owned(),
                designer_reg_no: "PE-12345".to_owned(),
                date_iso: "2026-12-07".to_owned(),
                client_name: "Civic Development".to_owned(),
                sheet_index: "1 OF 1".to_owned(),
            },
            revision: RevisionId::new(1),
            primitives: vec![SheetPrimitive::Line {
                a: [20.0, 20.0],
                b: [180.0, 20.0],
                layer: DrawingLayer::WallCut,
            }],
            clip_regions: Vec::new(),
        }
    }

    #[test]
    fn signs_and_verifies_pdf_a2b_detached_cms_envelope() -> Result<(), DrawError> {
        let sheet = sample_sheet();
        let opts = PdfA2bOptions {
            include_signature_placeholder: true,
            signature_contents_bytes: 2048,
            signer_name: Some("Ir. Farhan PE".to_owned()),
            reason: Some("Issued for Construction".to_owned()),
        };
        let artifact = to_pdf_a2b(&sheet, &opts)?;
        let signer = HmacSha256TestSigner::new("Ir. Farhan PE", b"super-secret-hsm-test-key")?;

        let signed = sign_pdf_a2b_detached(&artifact.bytes, &signer, "2026-12-07T06:30:00Z")?;
        let report =
            verify_pdf_a2b_signature(&signed, |digest, sig| signer.verify_digest(digest, sig))?;

        assert!(report.valid);
        assert!(report.digest_matches);
        assert!(report.signature_valid);
        assert_eq!(report.signer_cn, "Ir. Farhan PE");
        assert_eq!(report.signing_time_utc.as_deref(), Some("20261207063000Z"));
        assert!(report.cms_der_len > 100);
        assert_eq!(report.computed_sha256, artifact.content_sha256);

        // Wrong verification key fails signature check while digest still matches.
        let wrong_signer = HmacSha256TestSigner::new("Ir. Farhan PE", b"different-key")?;
        let wrong_key_report = verify_pdf_a2b_signature(&signed, |digest, sig| {
            wrong_signer.verify_digest(digest, sig)
        })?;
        assert!(!wrong_key_report.valid);
        assert!(wrong_key_report.digest_matches);
        assert!(!wrong_key_report.signature_valid);
        Ok(())
    }

    #[test]
    fn rejects_single_byte_tamper_anywhere_in_signed_pdf() -> Result<(), DrawError> {
        let sheet = sample_sheet();
        let opts = PdfA2bOptions {
            include_signature_placeholder: true,
            signature_contents_bytes: 2048,
            signer_name: Some("Principal Engineer".to_owned()),
            reason: None,
        };
        let artifact = to_pdf_a2b(&sheet, &opts)?;
        let signer = HmacSha256TestSigner::new("Principal Engineer", b"signing-key-2026")?;
        let signed = sign_pdf_a2b_detached(&artifact.bytes, &signer, "2026-12-07T07:00:00Z")?;

        // Tamper 1 byte inside the PDF body (first ByteRange slice).
        let mut tampered_body = signed.clone();
        tampered_body[40] ^= 0x01;
        let body_report = verify_pdf_a2b_signature(&tampered_body, |digest, sig| {
            signer.verify_digest(digest, sig)
        })?;
        assert!(!body_report.valid);
        assert!(!body_report.digest_matches);
        assert!(!body_report.signature_valid);

        // Tamper 1 byte inside the PDF trailer (second ByteRange slice).
        let mut tampered_tail = signed.clone();
        let tail_idx = tampered_tail.len() - 10;
        tampered_tail[tail_idx] ^= 0x01;
        let tail_report = verify_pdf_a2b_signature(&tampered_tail, |digest, sig| {
            signer.verify_digest(digest, sig)
        })?;
        assert!(!tail_report.valid);
        assert!(!tail_report.digest_matches);
        assert!(!tail_report.signature_valid);

        // Unsigned PDF without placeholder returns an error.
        let unsigned = to_pdf_a2b(&sheet, &PdfA2bOptions::default())?;
        assert!(sign_pdf_a2b_detached(&unsigned.bytes, &signer, "2026-12-07T07:00:00Z").is_err());
        Ok(())
    }
}
