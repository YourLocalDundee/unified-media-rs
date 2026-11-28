//! A minimal RSS/XML reader for the feed-shaped adapters.
//!
//! The old app runs `xml2js` with `explicitArray: true` and then indexes `[0]` everywhere, so what
//! it actually uses is "the first occurrence of each child element". That is all this reproduces:
//! each `<item>` becomes a map from child tag name to its first text content, namespace prefix
//! included (`nyaa:infoHash` stays `nyaa:infoHash`), which is how the adapters address them.

use std::collections::HashMap;

use quick_xml::events::Event;
use quick_xml::Reader;

/// One feed entry: the first text content of each child tag, plus those children's attributes.
///
/// Attributes are needed because several feeds carry the magnet and the size on an `<enclosure>` or
/// `<media:content>` element rather than in element text.
#[derive(Debug, Default, Clone)]
pub struct Item {
    text: HashMap<String, String>,
    attrs: HashMap<(String, String), String>,
}

impl Item {
    /// The first text content of a child, or an empty string — the `item.x?.[0] ?? ''` idiom.
    pub fn field(&self, tag: &str) -> &str {
        self.text.get(tag).map(String::as_str).unwrap_or_default()
    }

    /// An attribute of the first occurrence of a child element.
    pub fn attr(&self, tag: &str, attr: &str) -> &str {
        self.attrs
            .get(&(tag.to_string(), attr.to_string()))
            .map(String::as_str)
            .unwrap_or_default()
    }
}

/// Every `<item>` in a feed, in document order.
///
/// A malformed document yields whatever was read before the break rather than an error: the old app
/// parser throws and the adapter turns that into an empty list, and an adapter that returns nothing
/// is indistinguishable from one that parsed nothing.
pub fn items(xml: &str) -> Vec<Item> {
    items_named(xml, "item")
}

/// [`items`] for feeds whose entries are not called `<item>` — Atom uses `<entry>`.
pub fn items_named(xml: &str, item_tag: &str) -> Vec<Item> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    reader.config_mut().check_end_names = false;

    let mut items: Vec<Item> = Vec::new();
    let mut current: Option<Item> = None;
    let mut field: Option<String> = None;
    let mut text = String::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(start)) => {
                let name = String::from_utf8_lossy(start.name().as_ref()).into_owned();
                if name == item_tag {
                    current = Some(Item::default());
                    field = None;
                } else if let Some(item) = current.as_mut() {
                    record_attrs(item, &name, start.attributes());
                    field = Some(name);
                    text.clear();
                }
            }
            Ok(Event::Empty(empty)) => {
                // A self-closing element still counts as present, with empty text. `<enclosure/>`
                // is one of these, and it is where several feeds keep the magnet.
                if let Some(item) = current.as_mut() {
                    let name = String::from_utf8_lossy(empty.name().as_ref()).into_owned();
                    if name != item_tag {
                        record_attrs(item, &name, empty.attributes());
                        item.text.entry(name).or_default();
                    }
                }
            }
            Ok(Event::Text(t)) => {
                if field.is_some() {
                    text.push_str(&t.unescape().unwrap_or_default());
                }
            }
            Ok(Event::CData(data)) => {
                if field.is_some() {
                    text.push_str(&String::from_utf8_lossy(data.as_ref()));
                }
            }
            Ok(Event::End(end)) => {
                let name = String::from_utf8_lossy(end.name().as_ref()).into_owned();
                if name == item_tag {
                    if let Some(item) = current.take() {
                        items.push(item);
                    }
                    field = None;
                } else if let (Some(item), Some(open)) = (current.as_mut(), field.as_ref()) {
                    if *open == name {
                        // First occurrence wins, matching the `[0]` indexing on the old app.
                        item.text.entry(name).or_insert_with(|| text.clone());
                        field = None;
                        text.clear();
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    items
}

/// The first text content of a child, or an empty string — the `item.x?.[0] ?? ''` idiom.
pub fn field<'a>(item: &'a Item, name: &str) -> &'a str {
    item.field(name)
}

/// Record a child element's attributes, first occurrence winning as its text does.
fn record_attrs(
    item: &mut Item,
    tag: &str,
    attributes: quick_xml::events::attributes::Attributes<'_>,
) {
    for attribute in attributes.flatten() {
        let key = String::from_utf8_lossy(attribute.key.as_ref()).into_owned();
        let value = attribute.unescape_value().unwrap_or_default().into_owned();
        item.attrs.entry((tag.to_string(), key)).or_insert(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_items_with_namespaced_children_and_cdata() {
        let xml = r#"<rss><channel>
            <item>
              <title><![CDATA[A Release 1080p]]></title>
              <link>https://x/1.torrent</link>
              <nyaa:seeders>12</nyaa:seeders>
              <nyaa:infoHash>ABCDEF</nyaa:infoHash>
            </item>
            <item><title>Second &amp; last</title></item>
        </channel></rss>"#;
        let items = items(xml);
        assert_eq!(items.len(), 2);
        assert_eq!(field(&items[0], "title"), "A Release 1080p");
        assert_eq!(field(&items[0], "nyaa:seeders"), "12");
        assert_eq!(field(&items[0], "nyaa:infoHash"), "ABCDEF");
        assert_eq!(field(&items[1], "title"), "Second & last");
        assert_eq!(
            field(&items[1], "link"),
            "",
            "a missing child is an empty string"
        );
    }

    #[test]
    fn reads_attributes_off_self_closing_children() {
        let items = items(
            r#"<rss><item><enclosure url="magnet:?xt=urn:btih:abc" length="123"/></item></rss>"#,
        );
        assert_eq!(items[0].attr("enclosure", "url"), "magnet:?xt=urn:btih:abc");
        assert_eq!(items[0].attr("enclosure", "length"), "123");
        assert_eq!(items[0].attr("enclosure", "missing"), "");
    }

    #[test]
    fn keeps_the_first_of_a_repeated_child() {
        let items = items("<rss><item><guid>one</guid><guid>two</guid></item></rss>");
        assert_eq!(field(&items[0], "guid"), "one");
    }
}
