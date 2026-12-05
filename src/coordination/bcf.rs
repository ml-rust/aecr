//! Pure-Rust buildingSMART BCF 3.0 (`.bcfzip`) STORED-ZIP and XML writer and reader.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use aecr_pig::{ElementGuid, Sha256Hasher};
use serde::{Deserialize, Serialize};

use super::clash::{ClashKind, ClashRecord};
use super::error::CoordinationError;

const ZIP_LFH_SIG: u32 = 0x0403_4b50;
const ZIP_CDH_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_METHOD_STORED: u16 = 0;
const ZIP_VERSION_NEEDED: u16 = 20;
const ZIP_FLAG_UTF8: u16 = 1 << 11;

/// Single BCF 3.0 discussion comment attached to a [`BcfTopic`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BcfComment {
    /// RFC 4122 UUID string identifying this comment.
    pub guid: String,
    /// ISO-8601 UTC timestamp string (for example, `"2026-04-12T10:00:00Z"`).
    pub date: String,
    /// Author name or email address.
    pub author: String,
    /// Unescaped comment body text.
    pub comment: String,
}

/// Parsed or exported buildingSMART BCF 3.0 coordination topic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BcfTopic {
    /// RFC 4122 UUID string identifying this topic folder inside `.bcfzip`.
    pub guid: String,
    /// Short human-readable issue title.
    pub title: String,
    /// Detailed issue description.
    pub description: String,
    /// Workflow status string (`"Active"`, `"Reviewed"`, `"Approved"`, `"Resolved"`, etc.).
    pub status: String,
    /// Issue priority label (`"Critical"`, `"Major"`, `"Normal"`, etc.).
    pub priority: String,
    /// Optional assigned engineer or discipline lead.
    pub assigned_to: Option<String>,
    /// ISO-8601 UTC creation timestamp.
    pub creation_date: String,
    /// Topic creator name or email.
    pub creation_author: String,
    /// Optional 3D viewpoint / clash coordinate `[x, y, z]` in meters.
    pub clash_point: Option<[f64; 3]>,
    /// Selected IFC element GlobalIds referenced by the topic viewpoint.
    pub component_guids: Vec<ElementGuid>,
    /// Ordered discussion comments attached to the topic.
    pub comments: Vec<BcfComment>,
}

/// Exports `clashes` into a valid buildingSMART BCF 3.0 `.bcfzip` archive (STORED ZIP + CRC-32).
pub fn export_clashes_to_bcf3_zip(
    clashes: &[ClashRecord],
    project_name: &str,
    author: &str,
    date_iso: &str,
) -> Result<Vec<u8>, CoordinationError> {
    if project_name.trim().is_empty() {
        return Err(CoordinationError::InvalidModel(
            "BCF project_name must not be empty".to_owned(),
        ));
    }

    let mut entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(2 + clashes.len() * 2);

    let version_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<Version VersionId=\"3.0\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"/>\n";
    entries.push(("bcf.version".to_owned(), version_xml.as_bytes().to_vec()));

    let proj_guid = deterministic_uuid(format!("bcf3-project:{project_name}").as_bytes());
    let project_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<ProjectInfo>\n\
  <Project ProjectId=\"{proj_guid}\">\n\
    <Name>{}</Name>\n\
  </Project>\n\
</ProjectInfo>\n",
        xml_escape(project_name),
    );
    entries.push(("project.bcfp".to_owned(), project_xml.into_bytes()));

    for clash in clashes {
        let topic_guid = deterministic_uuid(format!("bcf3-topic:{}", clash.id).as_bytes());
        let vp_guid = deterministic_uuid(format!("bcf3-viewpoint:{}", clash.id).as_bytes());
        let title = format!("{} ({} vs {})", clash.id, clash.link_a, clash.link_b);
        let description = format_clash_description(clash);
        let status = clash.status.to_string();
        let priority = match clash.kind {
            ClashKind::Hard { .. } => "Critical",
            ClashKind::Duplicate => "Major",
            ClashKind::Clearance { .. } => "Normal",
        };

        let mut markup = String::new();
        markup.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Markup>\n");
        let _ = writeln!(
            markup,
            "  <Topic Guid=\"{topic_guid}\" TopicType=\"Clash\" TopicStatus=\"{}\">",
            xml_escape(&status),
        );
        let _ = writeln!(markup, "    <Title>{}</Title>", xml_escape(&title));
        let _ = writeln!(markup, "    <Priority>{}</Priority>", xml_escape(priority));
        let _ = writeln!(
            markup,
            "    <CreationDate>{}</CreationDate>",
            xml_escape(date_iso),
        );
        let _ = writeln!(
            markup,
            "    <CreationAuthor>{}</CreationAuthor>",
            xml_escape(author),
        );
        if let Some(assignee) = &clash.assignee {
            let _ = writeln!(
                markup,
                "    <AssignedTo>{}</AssignedTo>",
                xml_escape(assignee),
            );
        }
        let _ = writeln!(
            markup,
            "    <Description>{}</Description>",
            xml_escape(&description),
        );
        markup.push_str("  </Topic>\n");

        if let Some(comment_text) = &clash.comment {
            let comment_guid = deterministic_uuid(
                format!("bcf3-comment:{}:{}", clash.id, comment_text).as_bytes(),
            );
            markup.push_str("  <Comments>\n");
            let _ = writeln!(markup, "    <Comment Guid=\"{comment_guid}\">");
            let _ = writeln!(markup, "      <Date>{}</Date>", xml_escape(date_iso));
            let _ = writeln!(markup, "      <Author>{}</Author>", xml_escape(author));
            let _ = writeln!(
                markup,
                "      <Comment>{}</Comment>",
                xml_escape(comment_text),
            );
            markup.push_str("    </Comment>\n");
            markup.push_str("  </Comments>\n");
        } else {
            markup.push_str("  <Comments/>\n");
        }

        markup.push_str("  <Viewpoints>\n");
        let _ = writeln!(markup, "    <ViewPoint Guid=\"{vp_guid}\">");
        markup.push_str("      <Viewpoint>viewpoint.bcfv</Viewpoint>\n");
        markup.push_str("    </ViewPoint>\n");
        markup.push_str("  </Viewpoints>\n");
        markup.push_str("</Markup>\n");

        let [cx, cy, cz] = clash.clash_point;
        let viewpoint = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<VisualizationInfo Guid=\"{vp_guid}\">\n\
  <Components>\n\
    <Selection>\n\
      <Component IfcGuid=\"{}\"/>\n\
      <Component IfcGuid=\"{}\"/>\n\
    </Selection>\n\
  </Components>\n\
  <PerspectiveCamera>\n\
    <CameraViewPoint>\n\
      <X>{cx}</X>\n\
      <Y>{cy}</Y>\n\
      <Z>{cz}</Z>\n\
    </CameraViewPoint>\n\
    <CameraDirection>\n\
      <X>-0.5773502691896257</X>\n\
      <Y>-0.5773502691896257</Y>\n\
      <Z>-0.5773502691896257</Z>\n\
    </CameraDirection>\n\
    <CameraUpVector>\n\
      <X>0.0</X>\n\
      <Y>0.0</Y>\n\
      <Z>1.0</Z>\n\
    </CameraUpVector>\n\
    <FieldOfView>60.0</FieldOfView>\n\
    <AspectRatio>1.7777777777777777</AspectRatio>\n\
  </PerspectiveCamera>\n\
</VisualizationInfo>\n",
            xml_escape(clash.guid_a.as_str()),
            xml_escape(clash.guid_b.as_str()),
        );

        entries.push((format!("{topic_guid}/markup.bcf"), markup.into_bytes()));
        entries.push((
            format!("{topic_guid}/viewpoint.bcfv"),
            viewpoint.into_bytes(),
        ));
    }

    write_stored_zip(&entries)
}

/// Reads and validates a buildingSMART BCF 3.0 `.bcfzip` archive, returning all [`BcfTopic`]s.
pub fn import_bcf3_zip(bytes: &[u8]) -> Result<Vec<BcfTopic>, CoordinationError> {
    let files = read_stored_zip(bytes)?;

    let version_bytes = files.get("bcf.version").ok_or_else(|| {
        CoordinationError::InvalidArchive("BCF archive missing bcf.version".to_owned())
    })?;
    let version_str = std::str::from_utf8(version_bytes)
        .map_err(|err| CoordinationError::InvalidXml(format!("bcf.version UTF-8 error: {err}")))?;
    let version_doc = parse_xml_document(version_str)?;
    if version_doc.name != "Version" {
        return Err(CoordinationError::InvalidXml(format!(
            "expected <Version> root in bcf.version, got <{}>",
            version_doc.name
        )));
    }
    let version_id = version_doc.attr("VersionId").ok_or_else(|| {
        CoordinationError::InvalidXml("bcf.version missing VersionId attribute".to_owned())
    })?;
    if version_id != "3.0" {
        return Err(CoordinationError::InvalidXml(format!(
            "unsupported BCF version '{version_id}', expected '3.0'"
        )));
    }

    let mut topics = Vec::new();
    for (path, data) in &files {
        let Some(topic_dir) = path.strip_suffix("/markup.bcf") else {
            continue;
        };
        let markup_str = std::str::from_utf8(data)
            .map_err(|err| CoordinationError::InvalidXml(format!("{path} UTF-8 error: {err}")))?;
        let markup_doc = parse_xml_document(markup_str)?;
        let topic = parse_markup_topic(&markup_doc, topic_dir, &files)?;
        topics.push(topic);
    }

    Ok(topics)
}

fn format_clash_description(clash: &ClashRecord) -> String {
    let kind_desc = match clash.kind {
        ClashKind::Hard { penetration_m } => {
            format!("Hard clash (penetration {penetration_m:.4} m)")
        }
        ClashKind::Clearance {
            distance_m,
            required_clearance_m,
        } => {
            format!(
                "Clearance violation (measured {distance_m:.4} m < required {required_clearance_m:.4} m)"
            )
        }
        ClashKind::Duplicate => "Duplicate geometry".to_owned(),
    };
    format!(
        "Rule: {} | {} | Rev {}..={}",
        clash.rule_name, kind_desc, clash.first_seen_rev, clash.last_seen_rev
    )
}

fn parse_markup_topic(
    markup: &XmlElem,
    topic_dir: &str,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<BcfTopic, CoordinationError> {
    if markup.name != "Markup" {
        return Err(CoordinationError::InvalidXml(format!(
            "expected <Markup> root, got <{}>",
            markup.name
        )));
    }
    let topic_el = markup.child("Topic").ok_or_else(|| {
        CoordinationError::InvalidXml(format!("{topic_dir}/markup.bcf missing <Topic>"))
    })?;
    let guid = topic_el
        .attr("Guid")
        .ok_or_else(|| CoordinationError::InvalidXml("<Topic> missing Guid attribute".to_owned()))?
        .to_owned();
    let status = topic_el.attr("TopicStatus").unwrap_or("Active").to_owned();
    let title = topic_el.child_text("Title").unwrap_or_default();
    let description = topic_el.child_text("Description").unwrap_or_default();
    let priority = topic_el
        .child_text("Priority")
        .unwrap_or_else(|| "Normal".to_owned());
    let assigned_to = topic_el.child_text("AssignedTo").filter(|s| !s.is_empty());
    let creation_date = topic_el.child_text("CreationDate").unwrap_or_default();
    let creation_author = topic_el.child_text("CreationAuthor").unwrap_or_default();

    let mut comments = Vec::new();
    if let Some(comments_el) = markup.child("Comments") {
        for c_el in comments_el.children_named("Comment") {
            let c_guid = c_el
                .attr("Guid")
                .ok_or_else(|| {
                    CoordinationError::InvalidXml("<Comment> missing Guid attribute".to_owned())
                })?
                .to_owned();
            comments.push(BcfComment {
                guid: c_guid,
                date: c_el.child_text("Date").unwrap_or_default(),
                author: c_el.child_text("Author").unwrap_or_default(),
                comment: c_el.child_text("Comment").unwrap_or_default(),
            });
        }
    }

    let mut clash_point = None;
    let mut component_guids = Vec::new();
    if let Some(vps_el) = markup.child("Viewpoints")
        && let Some(vp_el) = vps_el.child("ViewPoint")
        && let Some(vp_file) = vp_el.child_text("Viewpoint")
    {
        let vp_path = format!("{topic_dir}/{vp_file}");
        let vp_bytes = files.get(&vp_path).ok_or_else(|| {
            CoordinationError::InvalidArchive(format!("referenced viewpoint '{vp_path}' missing"))
        })?;
        let vp_str = std::str::from_utf8(vp_bytes).map_err(|err| {
            CoordinationError::InvalidXml(format!("{vp_path} UTF-8 error: {err}"))
        })?;
        let vp_doc = parse_xml_document(vp_str)?;
        parse_viewpoint(&vp_doc, &mut clash_point, &mut component_guids)?;
    }

    Ok(BcfTopic {
        guid,
        title,
        description,
        status,
        priority,
        assigned_to,
        creation_date,
        creation_author,
        clash_point,
        component_guids,
        comments,
    })
}

fn parse_viewpoint(
    vp_doc: &XmlElem,
    clash_point: &mut Option<[f64; 3]>,
    component_guids: &mut Vec<ElementGuid>,
) -> Result<(), CoordinationError> {
    if vp_doc.name != "VisualizationInfo" {
        return Err(CoordinationError::InvalidXml(format!(
            "expected <VisualizationInfo>, got <{}>",
            vp_doc.name
        )));
    }
    if let Some(comps) = vp_doc.child("Components")
        && let Some(sel) = comps.child("Selection")
    {
        for comp in sel.children_named("Component") {
            let raw_guid = comp.attr("IfcGuid").ok_or_else(|| {
                CoordinationError::InvalidXml("<Component> missing IfcGuid attribute".to_owned())
            })?;
            component_guids.push(ElementGuid::parse(raw_guid)?);
        }
    }
    let camera = vp_doc
        .child("PerspectiveCamera")
        .or_else(|| vp_doc.child("OrthogonalCamera"));
    if let Some(cam) = camera
        && let Some(pt_el) = cam.child("CameraViewPoint")
    {
        let x = parse_xml_f64(pt_el, "X")?;
        let y = parse_xml_f64(pt_el, "Y")?;
        let z = parse_xml_f64(pt_el, "Z")?;
        *clash_point = Some([x, y, z]);
    }
    Ok(())
}

fn parse_xml_f64(parent: &XmlElem, tag: &str) -> Result<f64, CoordinationError> {
    let raw = parent.child_text(tag).ok_or_else(|| {
        CoordinationError::InvalidXml(format!("missing <{tag}> inside <{}>", parent.name))
    })?;
    let val: f64 = raw.trim().parse().map_err(|err| {
        CoordinationError::InvalidXml(format!("invalid f64 in <{tag}> ('{raw}'): {err}"))
    })?;
    if !val.is_finite() {
        return Err(CoordinationError::InvalidXml(format!(
            "non-finite f64 in <{tag}>: {val}"
        )));
    }
    Ok(val)
}

fn deterministic_uuid(seed: &[u8]) -> String {
    let digest = Sha256Hasher::digest(seed);
    let mut b = [0_u8; 16];
    b.copy_from_slice(&digest.0[..16]);
    // Set RFC 4122 version 4 and variant 1 bits.
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15],
    )
}

// ---------------------------------------------------------------------------
// IEEE 802.3 CRC-32 & Pure-Rust STORED ZIP Writer / Reader
// ---------------------------------------------------------------------------

/// Computes the standard IEEE 802.3 CRC-32 checksum (polynomial `0xEDB88320`).
fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

struct CentralDirEntry {
    name_bytes: Vec<u8>,
    crc32: u32,
    size: u32,
    local_offset: u32,
}

fn write_stored_zip(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>, CoordinationError> {
    let mut out = Vec::new();
    let mut cd_entries = Vec::with_capacity(entries.len());

    for (name, payload) in entries {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| {
            CoordinationError::InvalidArchive(format!("ZIP entry name too long: {name}"))
        })?;
        let size = u32::try_from(payload.len()).map_err(|_| {
            CoordinationError::InvalidArchive(format!("ZIP entry exceeds 4 GiB: {name}"))
        })?;
        let local_offset = u32::try_from(out.len()).map_err(|_| {
            CoordinationError::InvalidArchive("ZIP archive offset exceeds 4 GiB".to_owned())
        })?;
        let crc = crc32_ieee(payload);

        // Local File Header (30 bytes + filename + payload)
        out.extend_from_slice(&ZIP_LFH_SIG.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION_NEEDED.to_le_bytes());
        out.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&ZIP_METHOD_STORED.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0_u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes()); // compressed size
        out.extend_from_slice(&size.to_le_bytes()); // uncompressed size
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(payload);

        cd_entries.push(CentralDirEntry {
            name_bytes: name_bytes.to_vec(),
            crc32: crc,
            size,
            local_offset,
        });
    }

    let cd_offset = u32::try_from(out.len()).map_err(|_| {
        CoordinationError::InvalidArchive("ZIP central directory offset exceeds 4 GiB".to_owned())
    })?;

    for entry in &cd_entries {
        let name_len = u16::try_from(entry.name_bytes.len()).map_err(|_| {
            CoordinationError::InvalidArchive("ZIP entry name length overflow".to_owned())
        })?;
        out.extend_from_slice(&ZIP_CDH_SIG.to_le_bytes());
        out.extend_from_slice(&ZIP_VERSION_NEEDED.to_le_bytes()); // version made by
        out.extend_from_slice(&ZIP_VERSION_NEEDED.to_le_bytes()); // version needed
        out.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&ZIP_METHOD_STORED.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0_u16.to_le_bytes()); // mod date
        out.extend_from_slice(&entry.crc32.to_le_bytes());
        out.extend_from_slice(&entry.size.to_le_bytes());
        out.extend_from_slice(&entry.size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes()); // extra len
        out.extend_from_slice(&0_u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0_u16.to_le_bytes()); // disk number start
        out.extend_from_slice(&0_u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&0_u32.to_le_bytes()); // external attrs
        out.extend_from_slice(&entry.local_offset.to_le_bytes());
        out.extend_from_slice(&entry.name_bytes);
    }

    let cd_size = u32::try_from(out.len().saturating_sub(cd_offset as usize)).map_err(|_| {
        CoordinationError::InvalidArchive("ZIP central directory size overflow".to_owned())
    })?;
    let entry_count = u16::try_from(cd_entries.len()).map_err(|_| {
        CoordinationError::InvalidArchive("ZIP entry count exceeds u16::MAX".to_owned())
    })?;

    // End of Central Directory Record (22 bytes)
    out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0_u16.to_le_bytes()); // disk with cd
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes()); // comment len

    Ok(out)
}

fn read_stored_zip(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, CoordinationError> {
    if bytes.len() < 22 {
        return Err(CoordinationError::InvalidArchive(
            "ZIP archive shorter than 22-byte EOCD record".to_owned(),
        ));
    }

    let search_start = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    let mut pos = bytes.len() - 22;
    loop {
        if read_u32_le(bytes, pos)? == ZIP_EOCD_SIG {
            let comment_len = usize::from(read_u16_le(bytes, pos + 20)?);
            if pos + 22 + comment_len == bytes.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
        if pos == search_start {
            break;
        }
        pos -= 1;
    }

    let eocd = eocd_pos.ok_or_else(|| {
        CoordinationError::InvalidArchive("ZIP End of Central Directory signature not found".into())
    })?;

    let total_entries = usize::from(read_u16_le(bytes, eocd + 10)?);
    let cd_size = read_u32_le(bytes, eocd + 12)? as usize;
    let cd_offset = read_u32_le(bytes, eocd + 16)? as usize;
    let cd_end = cd_offset.checked_add(cd_size).ok_or_else(|| {
        CoordinationError::InvalidArchive("ZIP central directory overflow".into())
    })?;
    if cd_end > eocd {
        return Err(CoordinationError::InvalidArchive(
            "ZIP central directory extends past EOCD".to_owned(),
        ));
    }

    let mut files = BTreeMap::new();
    let mut cursor = cd_offset;
    for _ in 0..total_entries {
        if cursor + 46 > cd_end {
            return Err(CoordinationError::InvalidArchive(
                "truncated ZIP central directory header".to_owned(),
            ));
        }
        if read_u32_le(bytes, cursor)? != ZIP_CDH_SIG {
            return Err(CoordinationError::InvalidArchive(
                "invalid ZIP central directory header signature".to_owned(),
            ));
        }
        let method = read_u16_le(bytes, cursor + 10)?;
        if method != ZIP_METHOD_STORED {
            return Err(CoordinationError::InvalidArchive(format!(
                "unsupported ZIP compression method {method} (only STORED=0 supported)"
            )));
        }
        let expected_crc = read_u32_le(bytes, cursor + 16)?;
        let comp_size = read_u32_le(bytes, cursor + 20)? as usize;
        let uncomp_size = read_u32_le(bytes, cursor + 24)? as usize;
        if comp_size != uncomp_size {
            return Err(CoordinationError::InvalidArchive(format!(
                "STORED ZIP size mismatch: compressed {comp_size} != uncompressed {uncomp_size}"
            )));
        }
        let name_len = usize::from(read_u16_le(bytes, cursor + 28)?);
        let extra_len = usize::from(read_u16_le(bytes, cursor + 30)?);
        let comment_len = usize::from(read_u16_le(bytes, cursor + 32)?);
        let local_offset = read_u32_le(bytes, cursor + 42)? as usize;

        let name_start = cursor + 46;
        let name_end = name_start + name_len;
        let next_cursor = name_end + extra_len + comment_len;
        if next_cursor > cd_end {
            return Err(CoordinationError::InvalidArchive(
                "ZIP central directory entry exceeds central directory bounds".to_owned(),
            ));
        }
        let name_bytes = bytes.get(name_start..name_end).ok_or_else(|| {
            CoordinationError::InvalidArchive(
                "ZIP central directory entry name out of bounds".to_owned(),
            )
        })?;
        let name = std::str::from_utf8(name_bytes)
            .map_err(|err| {
                CoordinationError::InvalidArchive(format!("non-UTF-8 ZIP entry name: {err}"))
            })?
            .to_owned();

        // Read and verify Local File Header
        if local_offset + 30 > cd_offset {
            return Err(CoordinationError::InvalidArchive(format!(
                "ZIP local header out of bounds for '{name}'"
            )));
        }
        if read_u32_le(bytes, local_offset)? != ZIP_LFH_SIG {
            return Err(CoordinationError::InvalidArchive(format!(
                "invalid ZIP local file header signature for '{name}'"
            )));
        }
        let lfh_method = read_u16_le(bytes, local_offset + 8)?;
        if lfh_method != ZIP_METHOD_STORED {
            return Err(CoordinationError::InvalidArchive(format!(
                "local header compression method {lfh_method} != STORED for '{name}'"
            )));
        }
        let lfh_name_len = usize::from(read_u16_le(bytes, local_offset + 26)?);
        let lfh_extra_len = usize::from(read_u16_le(bytes, local_offset + 28)?);
        let data_start = local_offset + 30 + lfh_name_len + lfh_extra_len;
        let data_end = data_start.checked_add(uncomp_size).ok_or_else(|| {
            CoordinationError::InvalidArchive(format!("ZIP payload overflow for '{name}'"))
        })?;
        if data_end > cd_offset {
            return Err(CoordinationError::InvalidArchive(format!(
                "ZIP payload exceeds local data region for '{name}'"
            )));
        }

        let payload = bytes.get(data_start..data_end).ok_or_else(|| {
            CoordinationError::InvalidArchive(format!("ZIP payload out of bounds for '{name}'"))
        })?;
        let actual_crc = crc32_ieee(payload);
        if actual_crc != expected_crc {
            return Err(CoordinationError::InvalidArchive(format!(
                "CRC-32 mismatch for '{name}': expected {expected_crc:#010x}, got {actual_crc:#010x}"
            )));
        }

        files.insert(name, payload.to_vec());
        cursor = next_cursor;
    }

    Ok(files)
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, CoordinationError> {
    let end = offset.checked_add(2).ok_or_else(|| {
        CoordinationError::InvalidArchive("offset overflow reading u16".to_owned())
    })?;
    let slice = bytes.get(offset..end).ok_or_else(|| {
        CoordinationError::InvalidArchive("unexpected EOF reading u16".to_owned())
    })?;
    let arr: [u8; 2] = slice
        .try_into()
        .map_err(|_| CoordinationError::InvalidArchive("unexpected EOF reading u16".to_owned()))?;
    Ok(u16::from_le_bytes(arr))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, CoordinationError> {
    let end = offset.checked_add(4).ok_or_else(|| {
        CoordinationError::InvalidArchive("offset overflow reading u32".to_owned())
    })?;
    let slice = bytes.get(offset..end).ok_or_else(|| {
        CoordinationError::InvalidArchive("unexpected EOF reading u32".to_owned())
    })?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| CoordinationError::InvalidArchive("unexpected EOF reading u32".to_owned()))?;
    Ok(u32::from_le_bytes(arr))
}

// ---------------------------------------------------------------------------
// Minimal Pure-Rust XML Escaper & Tree Parser for BCF 3.0
// ---------------------------------------------------------------------------

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn xml_unescape(raw: &str) -> Result<String, CoordinationError> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after = &rest[amp_idx + 1..];
        let Some(semi_idx) = after.find(';') else {
            return Err(CoordinationError::InvalidXml(format!(
                "unterminated XML entity in '{raw}'"
            )));
        };
        let entity = &after[..semi_idx];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            num if num.starts_with('#') => {
                let code =
                    if let Some(hex) = num.strip_prefix("#x").or_else(|| num.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16)
                    } else {
                        num[1..].parse::<u32>()
                    }
                    .map_err(|_| {
                        CoordinationError::InvalidXml(format!(
                            "invalid numeric XML entity '&{entity};'"
                        ))
                    })?;
                let ch = char::from_u32(code).ok_or_else(|| {
                    CoordinationError::InvalidXml(format!(
                        "invalid Unicode scalar in XML entity '&{entity};'"
                    ))
                })?;
                out.push(ch);
            }
            other => {
                return Err(CoordinationError::InvalidXml(format!(
                    "unknown XML entity '&{other};'"
                )));
            }
        }
        rest = &after[semi_idx + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[derive(Debug, Clone)]
struct XmlElem {
    name: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<XmlElem>,
}

impl XmlElem {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    fn child(&self, name: &str) -> Option<&XmlElem> {
        self.children.iter().find(|c| c.name == name)
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlElem> {
        self.children.iter().filter(move |c| c.name == name)
    }

    fn child_text(&self, name: &str) -> Option<String> {
        self.child(name).map(|c| c.text.clone())
    }
}

struct XmlParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> XmlParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        while let Some(ch) = self.rest().chars().next() {
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn skip_misc(&mut self) -> Result<(), CoordinationError> {
        loop {
            self.skip_ws();
            if self.rest().starts_with("<?") {
                let end = self.rest().find("?>").ok_or_else(|| {
                    CoordinationError::InvalidXml("unterminated XML processing instruction".into())
                })?;
                self.pos += end + 2;
            } else if self.rest().starts_with("<!--") {
                let end = self.rest().find("-->").ok_or_else(|| {
                    CoordinationError::InvalidXml("unterminated XML comment".into())
                })?;
                self.pos += end + 3;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_name(&mut self) -> Result<String, CoordinationError> {
        let start = self.pos;
        for ch in self.rest().chars() {
            if ch.is_alphanumeric() || matches!(ch, '_' | '-' | ':' | '.') {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(CoordinationError::InvalidXml(format!(
                "expected XML identifier at byte {}",
                self.pos
            )));
        }
        Ok(self.src[start..self.pos].to_owned())
    }

    fn parse_element(&mut self) -> Result<XmlElem, CoordinationError> {
        self.skip_misc()?;
        if !self.rest().starts_with('<') {
            return Err(CoordinationError::InvalidXml(format!(
                "expected '<' at byte {}",
                self.pos
            )));
        }
        self.pos += 1;
        let name = self.parse_name()?;
        let mut attrs = Vec::new();

        loop {
            self.skip_ws();
            if self.rest().starts_with("/>") {
                self.pos += 2;
                return Ok(XmlElem {
                    name,
                    attrs,
                    text: String::new(),
                    children: Vec::new(),
                });
            }
            if self.rest().starts_with('>') {
                self.pos += 1;
                break;
            }
            let attr_name = self.parse_name()?;
            self.skip_ws();
            if !self.rest().starts_with('=') {
                return Err(CoordinationError::InvalidXml(format!(
                    "expected '=' after attribute '{attr_name}'"
                )));
            }
            self.pos += 1;
            self.skip_ws();
            let quote = self.rest().chars().next().ok_or_else(|| {
                CoordinationError::InvalidXml(format!("missing quote for attribute '{attr_name}'"))
            })?;
            if quote != '"' && quote != '\'' {
                return Err(CoordinationError::InvalidXml(format!(
                    "expected quote for attribute '{attr_name}'"
                )));
            }
            self.pos += 1;
            let val_end = self.rest().find(quote).ok_or_else(|| {
                CoordinationError::InvalidXml(format!(
                    "unterminated attribute value for '{attr_name}'"
                ))
            })?;
            let raw_val = &self.rest()[..val_end];
            self.pos += val_end + 1;
            attrs.push((attr_name, xml_unescape(raw_val)?));
        }

        let mut text = String::new();
        let mut children = Vec::new();

        loop {
            if self.rest().is_empty() {
                return Err(CoordinationError::InvalidXml(format!(
                    "unclosed XML element <{name}>"
                )));
            }
            if self.rest().starts_with("</") {
                self.pos += 2;
                let close_name = self.parse_name()?;
                self.skip_ws();
                if !self.rest().starts_with('>') {
                    return Err(CoordinationError::InvalidXml(format!(
                        "expected '>' in closing tag </{close_name}>"
                    )));
                }
                self.pos += 1;
                if close_name != name {
                    return Err(CoordinationError::InvalidXml(format!(
                        "mismatched closing tag: expected </{name}>, got </{close_name}>"
                    )));
                }
                break;
            }
            if self.rest().starts_with("<!--") {
                let end = self.rest().find("-->").ok_or_else(|| {
                    CoordinationError::InvalidXml("unterminated XML comment".into())
                })?;
                self.pos += end + 3;
                continue;
            }
            if self.rest().starts_with('<') {
                children.push(self.parse_element()?);
            } else {
                let next_lt = self.rest().find('<').unwrap_or(self.rest().len());
                let raw_chunk = &self.rest()[..next_lt];
                self.pos += next_lt;
                text.push_str(&xml_unescape(raw_chunk)?);
            }
        }

        Ok(XmlElem {
            name,
            attrs,
            text,
            children,
        })
    }
}

fn parse_xml_document(src: &str) -> Result<XmlElem, CoordinationError> {
    let trimmed = src.strip_prefix('\u{feff}').unwrap_or(src);
    let mut parser = XmlParser::new(trimmed);
    let root = parser.parse_element()?;
    parser.skip_misc()?;
    if !parser.rest().is_empty() {
        return Err(CoordinationError::InvalidXml(
            "unexpected trailing content after XML root element".to_owned(),
        ));
    }
    Ok(root)
}
