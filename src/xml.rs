//! Minimal pure-Rust XML escaper and DOM parser shared by BCF 3.0 and MS Project XML I/O.

#[derive(Debug, Clone)]
pub(crate) struct XmlElem {
    pub(crate) name: String,
    pub(crate) attrs: Vec<(String, String)>,
    pub(crate) text: String,
    pub(crate) children: Vec<XmlElem>,
}

impl XmlElem {
    pub(crate) fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn child(&self, name: &str) -> Option<&XmlElem> {
        self.children.iter().find(|c| c.name == name)
    }

    pub(crate) fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlElem> {
        self.children.iter().filter(move |c| c.name == name)
    }

    pub(crate) fn child_text(&self, name: &str) -> Option<String> {
        self.child(name).map(|c| c.text.clone())
    }
}

pub(crate) fn xml_escape(raw: &str) -> String {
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

pub(crate) fn xml_unescape(raw: &str) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after = &rest[amp_idx + 1..];
        let Some(semi_idx) = after.find(';') else {
            return Err(format!("unterminated XML entity in '{raw}'"));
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
                    .map_err(|_| format!("invalid numeric XML entity '&{entity};'"))?;
                let ch = char::from_u32(code)
                    .ok_or_else(|| format!("invalid Unicode scalar in XML entity '&{entity};'"))?;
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

    fn skip_misc(&mut self) -> Result<(), String> {
        loop {
            self.skip_ws();
            if self.rest().starts_with("<?") {
                let end = self
                    .rest()
                    .find("?>")
                    .ok_or_else(|| "unterminated XML processing instruction".to_owned())?;
                self.pos += end + 2;
            } else if self.rest().starts_with("<!--") {
                let end = self
                    .rest()
                    .find("-->")
                    .ok_or_else(|| "unterminated XML comment".to_owned())?;
                self.pos += end + 3;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_name(&mut self) -> Result<String, String> {
        let start = self.pos;
        for ch in self.rest().chars() {
            if ch.is_alphanumeric() || matches!(ch, '_' | '-' | ':' | '.') {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(format!("expected XML identifier at byte {}", self.pos));
        }
        Ok(self.src[start..self.pos].to_owned())
    }

    fn parse_element(&mut self) -> Result<XmlElem, String> {
        self.skip_misc()?;
        if !self.rest().starts_with('<') {
            return Err(format!("expected '<' at byte {}", self.pos));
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
                return Err(format!("expected '=' after attribute '{attr_name}'"));
            }
            self.pos += 1;
            self.skip_ws();
            let quote = self
                .rest()
                .chars()
                .next()
                .ok_or_else(|| format!("missing quote for attribute '{attr_name}'"))?;
            if quote != '"' && quote != '\'' {
                return Err(format!("expected quote for attribute '{attr_name}'"));
            }
            self.pos += 1;
            let val_end = self
                .rest()
                .find(quote)
                .ok_or_else(|| format!("unterminated attribute value for '{attr_name}'"))?;
            let raw_val = &self.rest()[..val_end];
            self.pos += val_end + 1;
            attrs.push((attr_name, xml_unescape(raw_val)?));
        }

        let mut text = String::new();
        let mut children = Vec::new();

        loop {
            if self.rest().is_empty() {
                return Err(format!("unclosed XML element <{name}>"));
            }
            if self.rest().starts_with("</") {
                self.pos += 2;
                let close_name = self.parse_name()?;
                self.skip_ws();
                if !self.rest().starts_with('>') {
                    return Err(format!("expected '>' in closing tag </{close_name}>"));
                }
                self.pos += 1;
                if close_name != name {
                    return Err(format!(
                        "mismatched closing tag: expected </{name}>, got </{close_name}>"
                    ));
                }
                break;
            }
            if self.rest().starts_with("<!--") {
                let end = self
                    .rest()
                    .find("-->")
                    .ok_or_else(|| "unterminated XML comment".to_owned())?;
                self.pos += end + 3;
                continue;
            }
            if let Some(after_cdata) = self.rest().strip_prefix("<![CDATA[") {
                let end = after_cdata
                    .find("]]>")
                    .ok_or_else(|| "unterminated CDATA section".to_owned())?;
                text.push_str(&after_cdata[..end]);
                self.pos += "<![CDATA[".len() + end + 3;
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

pub(crate) fn parse_xml_document(src: &str) -> Result<XmlElem, String> {
    let trimmed = src.strip_prefix('\u{feff}').unwrap_or(src);
    let mut parser = XmlParser::new(trimmed);
    let root = parser.parse_element()?;
    parser.skip_misc()?;
    if !parser.rest().is_empty() {
        return Err("unexpected trailing content after XML root element".to_owned());
    }
    Ok(root)
}
