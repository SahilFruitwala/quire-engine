//! Keep a catalog XMP `/Metadata` packet in step with an `/Info` update.
//!
//! This is a deliberately small, string-level editor for the six properties that mirror the
//! `/Info` keys the engine models. It handles both the element form
//! (`<dc:title><rdf:Alt><rdf:li ...>T</rdf:li></rdf:Alt></dc:title>`) and the attribute shorthand
//! (`pdf:Producer="P"`) of RDF/XML. Everything else in the packet is left byte for byte.
//! Packets that are not UTF-8 are left untouched.

use crate::ops::Metadata;

#[derive(Clone, Copy)]
enum Kind {
    /// A plain text property.
    Simple,
    /// A language alternative (`rdf:Alt`), written as the `x-default` entry.
    Alt,
    /// An ordered array (`rdf:Seq`) with one entry.
    Seq,
}

struct Prop {
    prefix: &'static str,
    ns: &'static str,
    name: &'static str,
    kind: Kind,
}

const DC: &str = "http://purl.org/dc/elements/1.1/";
const PDF: &str = "http://ns.adobe.com/pdf/1.3/";
const XMP: &str = "http://ns.adobe.com/xap/1.0/";

/// Return the packet with the properties given in `update` rewritten, or `None` when nothing
/// changed (or the packet cannot be edited safely).
pub(crate) fn update_xmp(packet: &[u8], update: &Metadata) -> Option<Vec<u8>> {
    let mut xml = std::str::from_utf8(packet).ok()?.to_string();
    let original = xml.clone();
    let fields: [(&Option<String>, Prop); 6] = [
        (
            &update.title,
            Prop {
                prefix: "dc",
                ns: DC,
                name: "title",
                kind: Kind::Alt,
            },
        ),
        (
            &update.author,
            Prop {
                prefix: "dc",
                ns: DC,
                name: "creator",
                kind: Kind::Seq,
            },
        ),
        (
            &update.subject,
            Prop {
                prefix: "dc",
                ns: DC,
                name: "description",
                kind: Kind::Alt,
            },
        ),
        (
            &update.keywords,
            Prop {
                prefix: "pdf",
                ns: PDF,
                name: "Keywords",
                kind: Kind::Simple,
            },
        ),
        (
            &update.creator,
            Prop {
                prefix: "xmp",
                ns: XMP,
                name: "CreatorTool",
                kind: Kind::Simple,
            },
        ),
        (
            &update.producer,
            Prop {
                prefix: "pdf",
                ns: PDF,
                name: "Producer",
                kind: Kind::Simple,
            },
        ),
    ];
    for (value, prop) in &fields {
        if let Some(v) = value {
            set_property(&mut xml, prop, v);
        }
    }
    (xml != original).then(|| xml.into_bytes())
}

fn set_property(xml: &mut String, prop: &Prop, value: &str) {
    let qname = format!("{}:{}", prop.prefix, prop.name);
    let mut found = false;

    // Element form: every `<qname ...>...</qname>`.
    let open = format!("<{qname}");
    let close = format!("</{qname}>");
    let mut from = 0;
    while let Some(rel) = xml[from..].find(&open) {
        let start = from + rel;
        let after = start + open.len();
        // Must be exactly this name, not a longer one sharing the prefix.
        match xml[after..].chars().next() {
            Some(c) if c == '>' || c == '/' || c.is_whitespace() => {}
            _ => {
                from = after;
                continue;
            }
        }
        let Some(tag_end_rel) = xml[after..].find('>') else {
            break;
        };
        let tag_end = after + tag_end_rel + 1;
        let self_closing = xml[..tag_end].ends_with("/>");
        let elem_end = if self_closing {
            tag_end
        } else {
            match xml[tag_end..].find(&close) {
                Some(r) => tag_end + r + close.len(),
                None => break,
            }
        };
        found = true;
        if value.is_empty() {
            xml.replace_range(start..elem_end, "");
            from = start;
        } else {
            let new = format!("<{qname}>{}</{qname}>", inner(prop.kind, value));
            xml.replace_range(start..elem_end, &new);
            from = start + new.len();
        }
    }

    // Attribute shorthand: ` qname="..."` / ` qname='...'`.
    let mut from = 0;
    while let Some(rel) = xml[from..].find(&qname) {
        let start = from + rel;
        let before_ok = xml[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace);
        let rest = &xml[start + qname.len()..];
        let eq = rest.len() - rest.trim_start().len();
        let rest_t = rest.trim_start();
        if !before_ok || !rest_t.starts_with('=') {
            from = start + qname.len();
            continue;
        }
        let after_eq = &rest_t[1..];
        let ws2 = after_eq.len() - after_eq.trim_start().len();
        let Some(quote) = after_eq
            .trim_start()
            .chars()
            .next()
            .filter(|c| *c == '"' || *c == '\'')
        else {
            from = start + qname.len();
            continue;
        };
        let val_start = start + qname.len() + eq + 1 + ws2 + 1;
        let Some(val_len) = xml[val_start..].find(quote) else {
            break;
        };
        let attr_end = val_start + val_len + 1;
        found = true;
        if value.is_empty() {
            // Remove the attribute together with its leading whitespace.
            let ws_start = xml[..start].trim_end().len();
            xml.replace_range(ws_start..attr_end, "");
            from = ws_start;
        } else {
            let escaped = escape(value);
            xml.replace_range(val_start..val_start + val_len, &escaped);
            from = val_start + escaped.len() + 1;
        }
    }

    if !found && !value.is_empty() {
        insert_property(xml, prop, &qname, value);
    }
}

/// Add a property absent from the packet to its first `rdf:Description`, declaring the
/// namespace there when the packet does not declare its prefix anywhere.
fn insert_property(xml: &mut String, prop: &Prop, qname: &str, value: &str) {
    let Some(start) = xml.find("<rdf:Description") else {
        return;
    };
    let Some(end_rel) = xml[start..].find('>') else {
        return;
    };
    let tag_end = start + end_rel; // index of '>'
    let self_closing = xml[..tag_end].ends_with('/');
    let elem = format!("<{qname}>{}</{qname}>", inner(prop.kind, value));
    let xmlns = if xml.contains(&format!("xmlns:{}=", prop.prefix)) {
        String::new()
    } else {
        format!(" xmlns:{}=\"{}\"", prop.prefix, prop.ns)
    };
    if self_closing {
        xml.replace_range(
            tag_end - 1..tag_end + 1,
            &format!("{xmlns}>{elem}</rdf:Description>"),
        );
    } else {
        xml.replace_range(tag_end..tag_end + 1, &format!("{xmlns}>{elem}"));
    }
}

fn inner(kind: Kind, value: &str) -> String {
    let v = escape(value);
    match kind {
        Kind::Simple => v,
        Kind::Alt => format!("<rdf:Alt><rdf:li xml:lang=\"x-default\">{v}</rdf:li></rdf:Alt>"),
        Kind::Seq => format!("<rdf:Seq><rdf:li>{v}</rdf:li></rdf:Seq>"),
    }
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserts_missing_property_with_namespace() {
        let x = br#"<x:xmpmeta><rdf:RDF><rdf:Description rdf:about=""/></rdf:RDF></x:xmpmeta>"#;
        let out = update_xmp(
            x,
            &Metadata {
                producer: Some("P".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains(r#"xmlns:pdf="http://ns.adobe.com/pdf/1.3/"><pdf:Producer>P</pdf:Producer></rdf:Description>"#), "{s}");
    }

    #[test]
    fn does_not_touch_longer_names() {
        let x = br#"<rdf:Description xmlns:dc="d"><dc:titleX>a</dc:titleX><dc:title>b</dc:title></rdf:Description>"#;
        let out = update_xmp(
            x,
            &Metadata {
                title: Some("c".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("<dc:titleX>a</dc:titleX>"));
        assert!(s.contains("x-default\">c</rdf:li>"));
    }
}
