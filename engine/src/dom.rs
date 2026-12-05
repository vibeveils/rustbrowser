//! Arena-allocated DOM tree.

use alloc::string::String;
use alloc::vec::Vec;

pub type NodeId = usize;

#[derive(Debug, Clone)]
pub enum NodeData {
    Document,
    Doctype(String),
    Element(ElementData),
    Text(String),
    Comment(String),
}

#[derive(Debug, Clone)]
pub struct ElementData {
    pub name: String,
    pub attrs: Vec<(String, String)>,
}

impl ElementData {
    pub fn attr(&self, n: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str())
    }
    pub fn id(&self) -> Option<&str> {
        self.attr("id")
    }
    pub fn has_class(&self, c: &str) -> bool {
        self.attr("class").map(|v| v.split_ascii_whitespace().any(|x| x == c)).unwrap_or(false)
    }
}

#[derive(Debug, Clone)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub data: NodeData,
}

pub struct Dom {
    pub nodes: Vec<Node>,
}

impl Dom {
    pub fn new() -> Dom {
        Dom { nodes: alloc::vec![Node { parent: None, children: Vec::new(), data: NodeData::Document }] }
    }
    pub const ROOT: NodeId = 0;

    pub fn create(&mut self, data: NodeData) -> NodeId {
        self.nodes.push(Node { parent: None, children: Vec::new(), data });
        self.nodes.len() - 1
    }
    pub fn append(&mut self, parent: NodeId, child: NodeId) {
        if let Some(p) = self.nodes[child].parent {
            self.nodes[p].children.retain(|&c| c != child);
        }
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
    }
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, before: NodeId) {
        if let Some(p) = self.nodes[child].parent {
            self.nodes[p].children.retain(|&c| c != child);
        }
        self.nodes[child].parent = Some(parent);
        let pos = self.nodes[parent].children.iter().position(|&c| c == before).unwrap_or(self.nodes[parent].children.len());
        self.nodes[parent].children.insert(pos, child);
    }
    pub fn elem(&self, id: NodeId) -> Option<&ElementData> {
        match &self.nodes[id].data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }
    pub fn elem_mut(&mut self, id: NodeId) -> Option<&mut ElementData> {
        match &mut self.nodes[id].data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }
    pub fn tag(&self, id: NodeId) -> &str {
        self.elem(id).map(|e| e.name.as_str()).unwrap_or("")
    }
    pub fn is(&self, id: NodeId, name: &str) -> bool {
        self.tag(id) == name
    }
    pub fn text_content(&self, id: NodeId) -> String {
        let mut s = String::new();
        self.collect_text(id, &mut s);
        s
    }
    fn collect_text(&self, id: NodeId, s: &mut String) {
        match &self.nodes[id].data {
            NodeData::Text(t) => s.push_str(t),
            _ => {
                for &c in &self.nodes[id].children {
                    self.collect_text(c, s);
                }
            }
        }
    }
    pub fn element_children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.nodes[id].children.iter().copied().filter(move |&c| matches!(self.nodes[c].data, NodeData::Element(_)))
    }
    /// Pre-order traversal of all descendants (not including `id`).
    pub fn descendants(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = self.nodes[id].children.iter().rev().copied().collect();
        while let Some(n) = stack.pop() {
            out.push(n);
            for &c in self.nodes[n].children.iter().rev() {
                stack.push(c);
            }
        }
        out
    }
    pub fn find_first(&self, name: &str) -> Option<NodeId> {
        self.descendants(Dom::ROOT).into_iter().find(|&n| self.is(n, name))
    }
    pub fn document_element(&self) -> Option<NodeId> {
        self.element_children(Dom::ROOT).next()
    }
    pub fn ancestor(&self, id: NodeId, name: &str) -> Option<NodeId> {
        let mut cur = self.nodes[id].parent;
        while let Some(c) = cur {
            if self.is(c, name) {
                return Some(c);
            }
            cur = self.nodes[c].parent;
        }
        None
    }
}
