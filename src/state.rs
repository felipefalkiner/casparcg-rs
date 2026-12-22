//! Estado publicado por OSC e pelo comando INFO: caminhos como `stage/layer/10/foreground/file/name`.

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
}

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}
impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Value::Int(v)
    }
}
impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Float(v)
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Value::Str(v.to_string())
    }
}
impl From<String> for Value {
    fn from(v: String) -> Self {
        Value::Str(v)
    }
}

pub struct Values(pub Vec<Value>);

impl<T: Into<Value>> From<T> for Values {
    fn from(v: T) -> Self {
        Values(vec![v.into()])
    }
}
impl<T: Into<Value>> From<Vec<T>> for Values {
    fn from(v: Vec<T>) -> Self {
        Values(v.into_iter().map(Into::into).collect())
    }
}

#[derive(Clone, Debug, Default)]
pub struct State(pub Vec<(String, Vec<Value>)>);

impl State {
    pub fn push(&mut self, path: impl Into<String>, values: impl Into<Values>) {
        self.0.push((path.into(), values.into().0));
    }

    pub fn extend(&mut self, prefix: &str, other: State) {
        self.0.extend(other.0.into_iter().map(|(k, v)| (format!("{prefix}/{k}"), v)));
    }

    /// XML do INFO. Nós numéricos viram `layer_10`, como no CasparCG.
    pub fn to_xml(&self, root: &str) -> String {
        #[derive(Default)]
        struct Node {
            children: Vec<(String, Node)>,
            values: Vec<String>,
        }
        fn write(name: &str, node: &Node, depth: usize, out: &mut String) {
            let pad = "   ".repeat(depth);
            for v in &node.values {
                out.push_str(&format!("{pad}<{name}>{}</{name}>\n", crate::params::xml_escape(v)));
            }
            if !node.children.is_empty() {
                out.push_str(&format!("{pad}<{name}>\n"));
                node.children.iter().for_each(|(n, c)| write(n, c, depth + 1, out));
                out.push_str(&format!("{pad}</{name}>\n"));
            }
        }
        let mut tree = Node::default();
        for (path, values) in &self.0 {
            let mut node = &mut tree;
            let mut parent = "";
            for part in path.split('/') {
                let numeric = part.bytes().all(|b| b.is_ascii_digit());
                let name = if numeric { format!("{parent}_{part}") } else { part.to_string() };
                let i = node.children.iter().position(|c| c.0 == name).unwrap_or_else(|| {
                    node.children.push((name, Node::default()));
                    node.children.len() - 1
                });
                node = &mut node.children[i].1;
                parent = part;
            }
            node.values.extend(values.iter().map(|v| match v {
                Value::Bool(b) => b.to_string(),
                Value::Int(i) => i.to_string(),
                Value::Float(f) => f.to_string(),
                Value::Str(s) => s.clone(),
            }));
        }
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
        if tree.children.is_empty() {
            out.push_str(&format!("<{root}/>\n"));
        }
        write(root, &tree, 0, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml() {
        let mut s = State::default();
        s.push("stage/layer/10/foreground/paused", false);
        s.push("stage/layer/10/foreground/file/time", vec![1.5, 10.0]);
        let xml = s.to_xml("channel");
        assert!(xml.contains("<layer_10>"), "{xml}");
        assert!(xml.contains("<time>1.5</time>\n") && xml.contains("<time>10</time>"), "{xml}");
    }
}
