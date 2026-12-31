//! The structure of a JSON or XML text, for the tree view.
//!
//! All the nodes are in one list, in the order of the text. A node only
//! remembers *where* its name and value are, so big files need little memory.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use quick_xml::{Reader, events::Event};

use crate::format::{self, Issue};

/// Long values are cut in the tree.
const MAX_PREVIEW: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `{ }`
    Object,
    /// `[ ]`
    Array,
    /// A JSON string, number, true, false or null.
    Value,
    /// An XML element.
    Element,
    /// An XML attribute.
    Attribute,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub kind: Kind,
    /// Number of nodes above this one.
    pub depth: u32,
    /// The parent. The first node is its own parent.
    parent: u32,
    /// The number of the first node after this one and its children.
    end: u32,
    /// Position among the children of the parent, from 0.
    position: u32,
    children: u32,
    /// The JSON key (with its quotes), or the XML name.
    name: Range<u32>,
    /// The JSON value, or the text of an XML element or attribute.
    value: Range<u32>,
    /// Where the node starts in the text.
    start: u32,
}

#[derive(Debug, Default)]
pub struct Tree {
    text: String,
    nodes: Vec<Node>,
}

impl Tree {
    pub fn parse_json(text: String) -> Result<Self, Issue> {
        // After this check the text is valid JSON, so the loop can be simple.
        format::check_json(&text)?;
        let mut tree = Self::default();
        let bytes = text.as_bytes();
        let mut open: Vec<usize> = Vec::new();
        let mut key: Option<Range<usize>> = None;
        let mut i = 0;
        while i < bytes.len() {
            let start = i;
            i += 1;
            match bytes[start] {
                b' ' | b'\t' | b'\r' | b'\n' | b',' | b':' => {}
                bracket @ (b'{' | b'[') => {
                    let kind = match bracket {
                        b'{' => Kind::Object,
                        _ => Kind::Array,
                    };
                    let name = key.take().unwrap_or(start..start);
                    open.push(tree.add(kind, open.last().copied(), name, start..start));
                }
                b'}' | b']' => {
                    if let Some(ix) = open.pop() {
                        tree.close(ix);
                        tree.nodes[ix].value.end = i as u32;
                    }
                }
                first => {
                    if first == b'"' {
                        while bytes[i] != b'"' {
                            i += if bytes[i] == b'\\' { 2 } else { 1 };
                        }
                        i += 1;
                    } else {
                        // A number, true, false or null.
                        while i < bytes.len()
                            && !matches!(bytes[i], b',' | b'}' | b']')
                            && !bytes[i].is_ascii_whitespace()
                        {
                            i += 1;
                        }
                    }
                    let parent = open.last().copied();
                    let in_object = parent.is_some_and(|ix| tree.nodes[ix].kind == Kind::Object);
                    if in_object && key.is_none() {
                        key = Some(start..i);
                    } else {
                        let name = key.take().unwrap_or(start..start);
                        tree.add(Kind::Value, parent, name, start..i);
                    }
                }
            }
        }
        tree.text = text;
        Ok(tree)
    }

    pub fn parse_xml(text: String) -> Result<Self, Issue> {
        format::check_xml(&text)?;
        let mut tree = Self::default();
        let mut reader = Reader::from_str(&text);
        let mut open: Vec<usize> = Vec::new();
        // Where a part of the text is. The reader does not copy the text.
        let place = |part: &[u8]| {
            let start = (part.as_ptr() as usize).checked_sub(text.as_ptr() as usize);
            let start = start.filter(|start| start + part.len() <= text.len());
            start.map(|start| start..start + part.len())
        };
        loop {
            let before = reader.buffer_position() as usize;
            // The text was checked, so there are no errors here.
            let Ok(event) = reader.read_event() else {
                break;
            };
            let after = reader.buffer_position() as usize;
            match &event {
                Event::Eof => break,
                Event::Start(tag) | Event::Empty(tag) => {
                    let name = place(tag.name().into_inner()).unwrap_or(before..before);
                    let ix = tree.add(
                        Kind::Element,
                        open.last().copied(),
                        name.clone(),
                        after..after,
                    );
                    tree.nodes[ix].start = before as u32;
                    for attribute in tag.attributes().flatten() {
                        let name = place(attribute.key.into_inner());
                        let value = match &attribute.value {
                            std::borrow::Cow::Borrowed(value) => place(value),
                            std::borrow::Cow::Owned(_) => None,
                        };
                        if let (Some(name), Some(value)) = (name, value) {
                            tree.add(Kind::Attribute, Some(ix), name, value);
                        }
                    }
                    if matches!(event, Event::Start(_)) {
                        open.push(ix);
                    } else {
                        tree.close(ix);
                    }
                }
                Event::End(_) => {
                    if let Some(ix) = open.pop() {
                        tree.close(ix);
                    }
                }
                Event::Text(_) | Event::GeneralRef(_) | Event::CData(_) => {
                    // "a &amp; b" arrives in three parts. Join them.
                    if let Some(ix) = open.last() {
                        let node = &mut tree.nodes[*ix];
                        if node.value.is_empty() {
                            let raw = &text[before..after];
                            if !raw.trim().is_empty() {
                                let spaces = raw.len() - raw.trim_start().len();
                                node.value = (before + spaces) as u32..after as u32;
                            }
                        } else if node.value.end == before as u32 {
                            node.value.end = after as u32;
                        }
                    }
                }
                _ => {}
            }
        }
        for node in &mut tree.nodes {
            let value = &text[node.value.start as usize..node.value.end as usize];
            node.value.end = node.value.start + value.trim_end().len() as u32;
        }
        tree.text = text;
        Ok(tree)
    }

    fn add(
        &mut self,
        kind: Kind,
        parent: Option<usize>,
        name: Range<usize>,
        value: Range<usize>,
    ) -> usize {
        let ix = self.nodes.len();
        let (position, depth) = match parent {
            Some(parent) => {
                let parent = &mut self.nodes[parent];
                parent.children += 1;
                (parent.children - 1, parent.depth + 1)
            }
            None => (0, 0),
        };
        self.nodes.push(Node {
            kind,
            depth,
            parent: parent.unwrap_or(ix) as u32,
            end: ix as u32 + 1,
            position,
            children: 0,
            start: if name.is_empty() {
                value.start
            } else {
                name.start
            } as u32,
            name: name.start as u32..name.end as u32,
            value: value.start as u32..value.end as u32,
        });
        ix
    }

    fn close(&mut self, ix: usize) {
        self.nodes[ix].end = self.nodes.len() as u32;
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn node(&self, ix: usize) -> &Node {
        &self.nodes[ix]
    }

    pub fn has_children(&self, ix: usize) -> bool {
        self.nodes[ix].children > 0
    }

    pub fn parent(&self, ix: usize) -> Option<usize> {
        let parent = self.nodes[ix].parent as usize;
        (parent != ix).then_some(parent)
    }

    fn slice(&self, range: &Range<u32>) -> &str {
        &self.text[range.start as usize..range.end as usize]
    }

    /// Where the node starts in the text, in bytes.
    pub fn offset(&self, ix: usize) -> usize {
        self.nodes[ix].start as usize
    }

    /// The name to show: a key, `[3]` for a list item, or an XML name.
    pub fn name(&self, ix: usize) -> String {
        let node = &self.nodes[ix];
        match node.kind {
            Kind::Element => self.slice(&node.name).to_string(),
            Kind::Attribute => format!("@{}", self.slice(&node.name)),
            _ if !node.name.is_empty() => self.key(node),
            _ if self.parent(ix).is_some() => format!("[{}]", node.position),
            _ => String::new(),
        }
    }

    /// The JSON key without quotes and escapes.
    fn key(&self, node: &Node) -> String {
        let raw = self.slice(&node.name);
        serde_json::from_str(raw).unwrap_or_else(|_| raw.to_string())
    }

    /// A short text to show after the name.
    pub fn preview(&self, ix: usize) -> String {
        let node = &self.nodes[ix];
        match node.kind {
            Kind::Object => format!("{{{}}}", node.children),
            Kind::Array => format!("[{}]", node.children),
            _ => {
                let value = self.slice(&node.value);
                let mut chars = value.chars();
                let short: String = chars.by_ref().take(MAX_PREVIEW).collect();
                let short = short.split_whitespace().collect::<Vec<_>>().join(" ");
                match chars.next() {
                    Some(_) => format!("{short}…"),
                    None => short,
                }
            }
        }
    }

    /// The complete value, for the clipboard. A string has no quotes.
    pub fn value(&self, ix: usize) -> String {
        let node = &self.nodes[ix];
        let raw = self.slice(&node.value);
        match node.kind {
            Kind::Value => serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.to_string()),
            Kind::Object | Kind::Array => raw.to_string(),
            Kind::Element | Kind::Attribute => match quick_xml::escape::unescape(raw) {
                Ok(text) if !raw.contains("<![CDATA[") => text.into_owned(),
                _ => raw.to_string(),
            },
        }
    }

    /// `user.address[0].city` in JSON, `/project/dependency[2]/@id` in XML.
    pub fn path(&self, ix: usize) -> String {
        let mut above = vec![ix];
        while let Some(parent) = self.parent(above[above.len() - 1]) {
            above.push(parent);
        }
        let mut path = String::new();
        for ix in above.into_iter().rev() {
            let node = &self.nodes[ix];
            match node.kind {
                Kind::Element => {
                    path.push('/');
                    path.push_str(self.slice(&node.name));
                    if let Some(number) = self.number_among_equals(ix) {
                        path.push_str(&format!("[{number}]"));
                    }
                }
                Kind::Attribute => {
                    path.push_str("/@");
                    path.push_str(self.slice(&node.name));
                }
                _ if !node.name.is_empty() => {
                    let key = self.key(node);
                    if is_simple_key(&key) {
                        if !path.is_empty() {
                            path.push('.');
                        }
                        path.push_str(&key);
                    } else {
                        path.push_str(&format!("[{}]", serde_json::json!(key)));
                    }
                }
                _ if self.parent(ix).is_some() => path.push_str(&self.name(ix)),
                _ => {}
            }
        }
        path
    }

    /// If other elements next to this one have the same name: 1, 2, 3…
    fn number_among_equals(&self, ix: usize) -> Option<usize> {
        let parent = self.parent(ix)?;
        let name = self.slice(&self.nodes[ix].name);
        let equal = self.children(parent).filter(|child| {
            let child = &self.nodes[*child];
            child.kind == Kind::Element && self.slice(&child.name) == name
        });
        let (mut number, mut count) = (0, 0);
        for child in equal {
            count += 1;
            if child == ix {
                number = count;
            }
        }
        (count > 1).then_some(number)
    }

    fn children(&self, ix: usize) -> impl Iterator<Item = usize> + '_ {
        let end = self.nodes[ix].end as usize;
        let next = move |ix: usize| (ix < end).then_some(ix);
        std::iter::successors(next(ix + 1), move |child| {
            next(self.nodes[*child].end as usize)
        })
    }

    /// The nodes to show, if these ones are open.
    pub fn visible(&self, expanded: &HashSet<usize>) -> Vec<usize> {
        let mut rows = Vec::new();
        let mut ix = 0;
        while ix < self.nodes.len() {
            rows.push(ix);
            ix = if expanded.contains(&ix) {
                ix + 1
            } else {
                self.nodes[ix].end as usize
            };
        }
        rows
    }

    /// After the text changed: for each old node that was visible, the same node
    /// in this tree. Nodes are the same if they have the same names above.
    pub fn same_nodes(&self, old: &Tree, expanded: &HashSet<usize>) -> HashMap<usize, usize> {
        let mut same = HashMap::new();
        if self.nodes.is_empty() || old.nodes.is_empty() {
            return same;
        }
        let mut open = vec![(0, 0)];
        same.insert(0, 0);
        while let Some((old_parent, new_parent)) = open.pop() {
            if !expanded.contains(&old_parent) {
                continue;
            }
            // Several XML elements can have one name, so number them.
            let mut new_children = HashMap::new();
            let mut numbers = HashMap::new();
            for child in self.children(new_parent) {
                let name = self.name(child);
                let number: &mut usize = numbers.entry(name.clone()).or_default();
                new_children.insert((name, *number), child);
                *number += 1;
            }
            numbers.clear();
            for child in old.children(old_parent) {
                let name = old.name(child);
                let number = numbers.entry(name.clone()).or_default();
                if let Some(new_child) = new_children.get(&(name, *number)) {
                    same.insert(child, *new_child);
                    open.push((child, *new_child));
                }
                *number += 1;
            }
        }
        same
    }
}

fn is_simple_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(tree: &Tree) -> Vec<(String, String)> {
        let nodes = 0..tree.len();
        nodes.map(|ix| (tree.path(ix), tree.preview(ix))).collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        let list = list.iter();
        list.map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn json_paths() {
        let text =
            r#"{ "user": {"address": [{"city": "L\"ón"}], "my key": -1.5e3}, "ok":true, "e":[] }"#;
        let tree = Tree::parse_json(text.into()).unwrap();
        assert_eq!(
            all(&tree),
            pairs(&[
                ("", "{3}"),
                ("user", "{2}"),
                ("user.address", "[1]"),
                ("user.address[0]", "{1}"),
                ("user.address[0].city", r#""L\"ón""#),
                (r#"user["my key"]"#, "-1.5e3"),
                ("ok", "true"),
                ("e", "[0]"),
            ])
        );
        assert_eq!(tree.value(4), "L\"ón");
        assert_eq!(tree.value(2), r#"[{"city": "L\"ón"}]"#);
        assert!(text[tree.offset(6)..].starts_with("\"ok\""));
        assert!(Tree::parse_json("{".into()).is_err());
        assert_eq!(
            all(&Tree::parse_json(" 5 ".into()).unwrap()),
            pairs(&[("", "5")])
        );
    }

    #[test]
    fn xml_paths() {
        let text = "<?xml version='1.0'?>\n<a id=\"1\">\n  <b>x &amp; y</b>\n  <b n='2'/><!-- c -->\n  <c> z </c>\n</a>";
        let tree = Tree::parse_xml(text.into()).unwrap();
        assert_eq!(
            all(&tree),
            pairs(&[
                ("/a", ""),
                ("/a/@id", "1"),
                ("/a/b[1]", "x &amp; y"),
                ("/a/b[2]", ""),
                ("/a/b[2]/@n", "2"),
                ("/a/c", "z"),
            ])
        );
        assert_eq!(tree.value(2), "x & y");
        assert!(text[tree.offset(3)..].starts_with("<b n="));
        assert!(Tree::parse_xml("<a>".into()).is_err());
    }

    #[test]
    fn open_nodes_stay_open_after_an_edit() {
        let old = Tree::parse_json(r#"{"a":[1,{"x":1}],"b":{"y":2}}"#.into()).unwrap();
        let new = Tree::parse_json(r#"{"new":0,"a":[1,{"x":1}],"b":{"y":2}}"#.into()).unwrap();
        let all = (0..old.len()).collect();
        let same = new.same_nodes(&old, &all);
        for ix in 0..old.len() {
            assert_eq!(new.path(same[&ix]), old.path(ix));
        }
        assert_eq!(new.same_nodes(&old, &HashSet::from([0])).len(), 3);
        assert_eq!(old.visible(&HashSet::new()), [0]);
        assert_eq!(old.visible(&HashSet::from([0, 5])), [0, 1, 5, 6]);
    }

    /// Deep and big files must not crash or be slow.
    #[test]
    fn big_trees() {
        let deep = format!("{}{}", "<a>".repeat(20_000), "</a>".repeat(20_000));
        assert_eq!(Tree::parse_xml(deep).unwrap().len(), 20_000);
        let items: Vec<String> = (0..200_000).map(|n| format!(r#"{{"id":{n}}}"#)).collect();
        let tree = Tree::parse_json(format!("[{}]", items.join(","))).unwrap();
        assert_eq!(tree.path(tree.len() - 1), "[199999].id");
        let all = (0..tree.len()).collect();
        assert_eq!(tree.same_nodes(&tree, &all).len(), tree.len());
    }
}
