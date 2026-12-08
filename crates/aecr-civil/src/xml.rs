//! Minimal pure-Rust strict XML DOM parser shared by LandXML and E57 readers.

const MAX_XML_DEPTH: usize = 256;

/// Parsed XML element node with attributes, child elements, and text content.
#[derive(Debug, Clone)]
pub(crate) struct XmlNode {
    pub(crate) name: String,
    pub(crate) attrs: Vec<(String, String)>,
    pub(crate) children: Vec<XmlNode>,
    pub(crate) text: String,
}

impl XmlNode {
    pub(crate) fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| local_name(k) == key)
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn first_child_named(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| local_name(&c.name) == name)
    }

    pub(crate) fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlNode> {
        self.children
            .iter()
            .filter(move |c| local_name(&c.name) == name)
    }
}

/// Returns the local tag or attribute name without any namespace prefix.
pub(crate) fn local_name(tag: &str) -> &str {
    match tag.rsplit_once(':') {
        Some((_, local)) => local,
        None => tag,
    }
}

/// Parses a strict XML document string into a root [`XmlNode`].
pub(crate) fn parse_xml_document(xml: &str) -> Result<XmlNode, String> {
    let mut parser = XmlParser::new(xml);
    parser.skip_prolog_misc()?;
    if parser.is_eof() {
        return Err("empty XML document".to_owned());
    }
    let root = parser.parse_element(0)?;
    parser.skip_prolog_misc()?;
    if !parser.is_eof() {
        return Err(format!(
            "unexpected trailing content after </{}> at byte offset {}",
            root.name, parser.pos
        ));
    }
    Ok(root)
}

struct XmlParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> XmlParser<'a> {
    fn new(src: &'a str) -> Self {
        let trimmed = src.strip_prefix('\u{feff}').unwrap_or(src);
        Self {
            src: trimmed,
            pos: 0,
        }
    }

    fn remaining(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn skip_whitespace(&mut self) {
        while let Some(ch) = self.remaining().chars().next() {
            if ch.is_ascii_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn starts_with(&self, pat: &str) -> bool {
        self.remaining().starts_with(pat)
    }

    fn skip_prolog_misc(&mut self) -> Result<(), String> {
        loop {
            self.skip_whitespace();
            if self.starts_with("<!--") {
                self.consume_until("-->", "unterminated XML comment")?;
            } else if self.starts_with("<?") {
                self.consume_until("?>", "unterminated XML processing instruction")?;
            } else if self.starts_with("<!DOCTYPE") {
                self.consume_until(">", "unterminated DOCTYPE declaration")?;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn consume_until(&mut self, delim: &str, err_msg: &str) -> Result<&'a str, String> {
        let rem = self.remaining();
        let found = rem.find(delim).ok_or_else(|| err_msg.to_owned())?;
        let slice = &rem[..found];
        self.pos += found + delim.len();
        Ok(slice)
    }

    fn parse_name(&mut self) -> Result<&'a str, String> {
        let start = self.pos;
        for (offset, ch) in self.remaining().char_indices() {
            let valid = if offset == 0 {
                ch.is_ascii_alphabetic() || ch == '_' || ch == ':'
            } else {
                ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':')
            };
            if !valid {
                break;
            }
            self.pos = start + offset + ch.len_utf8();
        }
        if self.pos == start {
            return Err(format!(
                "expected XML identifier at byte offset {}",
                self.pos
            ));
        }
        Ok(&self.src[start..self.pos])
    }

    fn parse_attr_value(&mut self) -> Result<String, String> {
        let quote = self
            .remaining()
            .chars()
            .next()
            .filter(|&c| c == '"' || c == '\'')
            .ok_or_else(|| {
                format!(
                    "expected quoted attribute value at byte offset {}",
                    self.pos
                )
            })?;
        self.pos += quote.len_utf8();
        let start = self.pos;
        let rem = self.remaining();
        let end_rel = rem.find(quote).ok_or_else(|| {
            format!("unterminated attribute value starting at byte offset {start}")
        })?;
        let raw = &rem[..end_rel];
        self.pos += end_rel + quote.len_utf8();
        unescape_xml(raw)
    }

    fn parse_element(&mut self, depth: usize) -> Result<XmlNode, String> {
        if depth > MAX_XML_DEPTH {
            return Err("XML nesting exceeds maximum allowed depth".to_owned());
        }
        if !self.starts_with("<") {
            return Err(format!("expected '<' at byte offset {}", self.pos));
        }
        self.pos += 1;
        let name = self.parse_name()?.to_owned();
        let mut attrs = Vec::new();

        loop {
            self.skip_whitespace();
            if self.starts_with("/>") {
                self.pos += 2;
                return Ok(XmlNode {
                    name,
                    attrs,
                    children: Vec::new(),
                    text: String::new(),
                });
            }
            if self.starts_with(">") {
                self.pos += 1;
                break;
            }
            if self.is_eof() {
                return Err(format!("unterminated opening tag <{name}>"));
            }
            let attr_name = self.parse_name()?.to_owned();
            self.skip_whitespace();
            if !self.starts_with("=") {
                return Err(format!(
                    "expected '=' after attribute '{attr_name}' in <{name}>"
                ));
            }
            self.pos += 1;
            self.skip_whitespace();
            let attr_val = self.parse_attr_value()?;
            attrs.push((attr_name, attr_val));
        }

        let mut children = Vec::new();
        let mut text = String::new();

        loop {
            if self.is_eof() {
                return Err(format!("unexpected EOF before closing tag </{name}>"));
            }
            if self.starts_with("</") {
                self.pos += 2;
                let close_name = self.parse_name()?;
                self.skip_whitespace();
                if !self.starts_with(">") {
                    return Err(format!("expected '>' in closing tag </{close_name}>"));
                }
                self.pos += 1;
                if close_name != name {
                    return Err(format!(
                        "mismatched closing tag </{close_name}> for opening tag <{name}>"
                    ));
                }
                break;
            } else if self.starts_with("<!--") {
                self.consume_until("-->", "unterminated XML comment")?;
            } else if self.starts_with("<![CDATA[") {
                self.pos += "<![CDATA[".len();
                let cdata = self.consume_until("]]>", "unterminated CDATA section")?;
                text.push_str(cdata);
            } else if self.starts_with("<?") {
                self.consume_until("?>", "unterminated XML processing instruction")?;
            } else if self.starts_with("<") {
                children.push(self.parse_element(depth + 1)?);
            } else {
                let rem = self.remaining();
                let next_lt = rem.find('<').unwrap_or(rem.len());
                let raw_chunk = &rem[..next_lt];
                self.pos += next_lt;
                text.push_str(&unescape_xml(raw_chunk)?);
            }
        }

        Ok(XmlNode {
            name,
            attrs,
            children,
            text,
        })
    }
}

fn unescape_xml(raw: &str) -> Result<String, String> {
    if !raw.contains('&') {
        return Ok(raw.to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after = &rest[amp_idx + 1..];
        let semi_idx = after
            .find(';')
            .ok_or_else(|| format!("unterminated XML entity in '{raw}'"))?;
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
                            .map_err(|_| format!("invalid hex XML entity '&{entity};'"))?
                    } else {
                        num[1..]
                            .parse::<u32>()
                            .map_err(|_| format!("invalid decimal XML entity '&{entity};'"))?
                    };
                let ch = char::from_u32(code).ok_or_else(|| {
                    format!("invalid Unicode scalar value in XML entity '&{entity};'")
                })?;
                out.push(ch);
            }
            other => {
                return Err(format!("unknown XML entity '&{other};'"));
            }
        }
        rest = &after[semi_idx + 1..];
    }
    out.push_str(rest);
    Ok(out)
}
