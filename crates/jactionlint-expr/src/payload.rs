//! The check of the properties of `github.event` against the payloads of the webhook events (event_payload.go).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use super::ExprError;
use super::ast::ExprNode;
use super::payload_data::{EVENT_PAYLOAD_OBJECTS, EVENT_PAYLOADS};
use jactionlint_core::gofmt::{go_quote, go_to_lower, sorted_quotes};

/// What is known about a value of the payload (`payloadShape`). `None` (as `Option<Arc<PayloadShape>>`) is a value
/// which is not looked into: a scalar, something arbitrary or something unknown.
#[derive(Debug, Default)]
pub(super) struct PayloadShape {
    /// An object whose properties are all known.
    props: Option<HashMap<String, Shape>>,
    /// An array of objects of this shape. `None` for an array of anything.
    elem: Shape,
    array: bool,
}

type Shape = Option<Arc<PayloadShape>>;

/// The parser of the text of a shape (`payloadParser`).
struct PayloadParser<'a, 'l> {
    src: &'a [u8],
    text: &'a str,
    pos: usize,
    loader: &'l mut PayloadLoader,
}

/// Parses the objects of `EVENT_PAYLOAD_OBJECTS`, which refer to each other by name (`payloadLoader`).
struct PayloadLoader {
    objects: HashMap<String, Arc<PayloadShape>>,
}

impl PayloadLoader {
    fn object(&mut self, name: &str) -> Arc<PayloadShape> {
        if let Some(s) = self.objects.get(name) {
            return s.clone();
        }
        let Some(&(_, text)) = EVENT_PAYLOAD_OBJECTS.iter().find(|(n, _)| *n == name) else {
            panic!("event payload object is not defined: {name}"); // the generated table is wrong
        };
        let s = PayloadParser::new(text, self).shape();
        self.objects.insert(name.to_string(), s.clone());
        s
    }
}

impl<'a, 'l> PayloadParser<'a, 'l> {
    fn new(text: &'a str, loader: &'l mut PayloadLoader) -> PayloadParser<'a, 'l> {
        PayloadParser { src: text.as_bytes(), text, pos: 0, loader }
    }

    fn skip_space(&mut self) {
        while self.pos < self.src.len() && matches!(self.src[self.pos], b' ' | b'\t' | b'\n' | b'\r') {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> u8 {
        self.skip_space();
        self.src.get(self.pos).copied().unwrap_or(0)
    }

    fn expect(&mut self, c: u8) {
        if self.peek() != c {
            panic!("event payload shape is malformed at {}", char::from(c)); // the generated table is wrong
        }
        self.pos += 1;
    }

    fn name(&mut self) -> &'a str {
        self.skip_space();
        let start = self.pos;
        while self.pos < self.src.len() && !b"{}[],:@ \t\r\n".contains(&self.src[self.pos]) {
            self.pos += 1;
        }
        &self.text[start..self.pos]
    }

    /// Parses a shape: an object {...}, an array [shape] or a reference @name.
    fn shape(&mut self) -> Arc<PayloadShape> {
        match self.peek() {
            b'@' => {
                self.pos += 1;
                let name = self.name();
                return self.loader.object(name);
            }
            b'[' => {
                self.pos += 1;
                let mut s = PayloadShape { array: true, ..Default::default() };
                if self.peek() != b']' {
                    s.elem = Some(self.shape());
                }
                self.expect(b']');
                return Arc::new(s);
            }
            _ => {}
        }
        self.expect(b'{');
        let mut props = HashMap::new();
        while self.peek() != b'}' {
            let name = self.name();
            let mut sub = None;
            if self.peek() == b':' {
                self.pos += 1;
                sub = Some(self.shape());
            }
            props.insert(name.to_string(), sub);
            if self.peek() == b',' {
                self.pos += 1;
            }
        }
        self.expect(b'}');
        Arc::new(PayloadShape { props: Some(props), ..Default::default() })
    }
}

/// The shapes of the payloads by event name, parsed on first use (`loadPayloadShapes`).
fn payload_shapes() -> &'static HashMap<String, Arc<PayloadShape>> {
    static SHAPES: OnceLock<HashMap<String, Arc<PayloadShape>>> = OnceLock::new();
    SHAPES.get_or_init(|| {
        let mut loader = PayloadLoader { objects: HashMap::new() };
        let mut shapes = HashMap::with_capacity(EVENT_PAYLOADS.len());
        for &(name, text) in EVENT_PAYLOADS {
            if !text.starts_with('=') {
                let s = PayloadParser::new(text, &mut loader).shape();
                shapes.insert(name.to_string(), s);
            }
        }
        for &(name, text) in EVENT_PAYLOADS {
            if let Some(alias) = text.strip_prefix('=')
                && let Some(s) = shapes.get(alias).cloned()
            {
                shapes.insert(name.to_string(), s);
            }
        }
        shapes
    })
}

/// The shape of a value which has the shape of a or of b (`unionPayloadShapes`). A property is known when it is
/// known in a or in b; anything which is not known in one of them is not known.
fn union_payload_shapes(a: &Shape, b: &Shape) -> Shape {
    let (a, b) = (a.as_ref()?, b.as_ref()?);
    match (&a.props, &b.props) {
        (Some(ap), Some(bp)) => {
            if Arc::ptr_eq(a, b) {
                return Some(a.clone());
            }
            let mut props = ap.clone();
            for (k, v) in bp {
                let merged = match props.get(k) {
                    Some(old) => union_payload_shapes(old, v),
                    None => v.clone(),
                };
                props.insert(k.clone(), merged);
            }
            Some(Arc::new(PayloadShape { props: Some(props), ..Default::default() }))
        }
        _ if a.array && b.array => {
            Some(Arc::new(PayloadShape { array: true, elem: union_payload_shapes(&a.elem, &b.elem), props: None }))
        }
        _ => None,
    }
}

/// The name of the payload which has the properties of the payloads of all the events.
const PAYLOAD_UNIVERSE: &str = "*";

/// What is known of `github.event` of a workflow (`eventPayload`).
#[derive(Debug, Clone)]
pub struct EventPayload {
    shape: Arc<PayloadShape>,
    /// The events of the workflow when the shape is the union of their payloads. `None` when it is the union of
    /// the payloads of all the events.
    events: Option<Vec<String>>,
}

impl EventPayload {
    /// The events whose payloads the shape is the union of, or `None` when it is the union of the payloads of all the
    /// events (`eventPayload.events`).
    pub fn events(&self) -> Option<&[String]> {
        self.events.as_deref()
    }
}

/// What is known of `github.event` of a workflow whose triggers are the webhook events of the names, in the order
/// of `on:` (the loop of `payloadOfWorkflow` in event_payload.go). It is `None` when an event has no known payload,
/// or when there is no event.
///
/// With `strict`, the properties are those of the payloads of the events. Without it, they are those of the
/// payloads of all the events, so that only a property which no event has, a typo, is reported.
///
/// TODO: the rest of `payloadOfWorkflow` needs the workflow syntax tree: the payload is not known of composite
/// actions, and of workflows which have an event which is not a webhook event (such as `workflow_call`,
/// `workflow_dispatch`, `repository_dispatch` or `schedule`); the caller must not call this then.
/// `Config.strictEventPayloads` decides `strict`.
pub fn payload_of_webhook_events(names: &[&str], strict: bool) -> Option<EventPayload> {
    if names.is_empty() {
        return None;
    }
    let shapes = payload_shapes();
    let mut shape: Shape = None;
    let mut events: Vec<String> = Vec::new();
    for &name in names {
        let s = shapes.get(name)?;
        if events.iter().any(|e| e == name) {
            continue;
        }
        events.push(name.to_string());
        shape = match shape {
            None => Some(s.clone()),
            Some(prev) => union_payload_shapes(&Some(prev), &Some(s.clone())),
        };
    }
    let mut events = Some(events);
    if !strict {
        shape = shapes.get(PAYLOAD_UNIVERSE).cloned();
        events = None;
    }
    let shape = shape?;
    shape.props.as_ref()?;
    Some(EventPayload { shape, events })
}

/// A place in the payload while an expression is followed down from `github.event` (`payloadRef`).
#[derive(Debug, Clone)]
struct PayloadRef {
    /// The shape of the value. When `filtered`, the value is the array which `.*` made and the shape is the shape
    /// of its elements.
    shape: Arc<PayloadShape>,
    filtered: bool,
    /// The expression which got here, for messages.
    path: String,
}

/// The name of the property of the `github` variable which the node reads: `github.event` or `github['event']`.
fn github_property(n: &ExprNode) -> Option<String> {
    match n {
        ExprNode::ObjectDeref { property, .. } => Some(property.clone()),
        ExprNode::IndexAccess { index, .. } => match &**index {
            ExprNode::String { value, .. } => Some(go_to_lower(value)),
            _ => None,
        },
        _ => None,
    }
}

/// The number of properties which a message lists.
const MAX_LISTED_PAYLOAD_PROPS: usize = 24;

impl EventPayload {
    /// Reports the properties of `github.event` which the payloads do not have (`checkEventPayload`). What is
    /// below a value which is not known is not checked.
    pub(super) fn check(&self, expr: &ExprNode, errs: &mut Vec<ExprError>) {
        self.walk(expr, errs);
    }

    /// Visits the node after its children, in the order of `VisitExprNode`, and returns its place in the payload.
    fn walk(&self, n: &ExprNode, errs: &mut Vec<ExprError>) -> Option<PayloadRef> {
        let recv = match n {
            ExprNode::ObjectDeref { receiver, .. } | ExprNode::ArrayDeref { receiver } => {
                let r = self.walk(receiver, errs);
                (receiver, r)
            }
            ExprNode::IndexAccess { operand, index } => {
                self.walk(index, errs);
                let r = self.walk(operand, errs);
                (operand, r)
            }
            ExprNode::NotOp { operand, .. } => {
                self.walk(operand, errs);
                return None;
            }
            ExprNode::CompareOp { left, right, .. } | ExprNode::LogicalOp { left, right, .. } => {
                self.walk(left, errs);
                self.walk(right, errs);
                return None;
            }
            ExprNode::FuncCall { args, .. } => {
                for a in args {
                    self.walk(a, errs);
                }
                return None;
            }
            _ => return None,
        };
        let (recv, r) = recv;
        if let ExprNode::Variable { name, .. } = &**recv {
            if name == "github" && github_property(n).as_deref() == Some("event") {
                return Some(PayloadRef {
                    shape: self.shape.clone(),
                    filtered: false,
                    path: "github.event".to_string(),
                });
            }
            return None;
        }
        let next = self.step(n, &r?, errs)?;
        Some(next)
    }

    /// Follows a property, an index or `.*` of the node from the place (`stepPayload`). It reports a property
    /// which the payload does not have. It returns `None` when nothing more is known.
    fn step(&self, n: &ExprNode, r: &PayloadRef, errs: &mut Vec<ExprError>) -> Option<PayloadRef> {
        match n {
            ExprNode::ObjectDeref { property, .. } => self.lookup_prop(n, r, property, errs),
            ExprNode::IndexAccess { index, .. } => {
                if let ExprNode::String { value, .. } = &**index {
                    return self.lookup_prop(n, r, &go_to_lower(value), errs);
                }
                if r.shape.array && !r.filtered {
                    return Some(PayloadRef {
                        shape: r.shape.elem.clone()?,
                        filtered: false,
                        path: format!("{}[]", r.path),
                    });
                }
                None
            }
            ExprNode::ArrayDeref { .. } => {
                if r.shape.array {
                    // The filter of an array of arrays flattens them
                    return Some(PayloadRef {
                        shape: r.shape.elem.clone()?,
                        filtered: true,
                        path: format!("{}.*", r.path),
                    });
                }
                None
            }
            _ => None,
        }
    }

    fn lookup_prop(&self, n: &ExprNode, r: &PayloadRef, prop: &str, errs: &mut Vec<ExprError>) -> Option<PayloadRef> {
        let props = r.shape.props.as_ref()?;
        let Some(sub) = props.get(prop) else {
            self.report_unknown_prop(n, &r.path, prop, props, errs);
            return None;
        };
        Some(PayloadRef { shape: sub.clone()?, filtered: r.filtered, path: format!("{}.{prop}", r.path) })
    }

    fn report_unknown_prop(
        &self,
        n: &ExprNode,
        path: &str,
        prop: &str,
        props: &HashMap<String, Shape>,
        errs: &mut Vec<ExprError>,
    ) {
        let mut names: Vec<&str> = props.keys().map(String::as_str).collect();
        names.sort_unstable();

        let mut b = format!("property {} is not defined in {path}", go_quote(prop));
        match &self.events {
            None => b.push_str(": no webhook event has it in its payload"),
            Some(events) if events.len() == 1 => {
                b.push_str(", the payload of the event ");
                b.push_str(&go_quote(&events[0]));
            }
            Some(events) => {
                b.push_str(", the payload of the events ");
                b.push_str(&sorted_quotes(events));
            }
        }
        if let Some(s) = did_you_mean(prop, &names) {
            b.push_str(". did you mean ");
            b.push_str(&go_quote(s));
            b.push('?');
        } else if names.len() <= MAX_LISTED_PAYLOAD_PROPS {
            b.push_str(". available properties are ");
            b.push_str(&sorted_quotes(&names));
        }
        errs.push(ExprError::at_token("undefined-property", n.token(), b));
    }
}

/// The candidate which is the most similar to the word, or `None` when no candidate is similar enough to be a
/// plausible typo (`didYouMean` in config_rules.go).
pub fn did_you_mean<'c, S: AsRef<str>>(word: &str, candidates: &'c [S]) -> Option<&'c str> {
    let word = go_to_lower(word);
    let mut best: Option<(&str, usize)> = None;
    for c in candidates {
        let c = c.as_ref();
        let lc = go_to_lower(c);
        let mut d = edit_distance(&word, &lc);
        if word.len() >= 3 && lc.starts_with(&word) {
            d = 1; // an abbreviation of the key
        }
        let l = word.len().max(c.len());
        let limit = if l >= 10 { l / 4 } else { 2 }; // allow more typos in long names
        if d > limit {
            continue;
        }
        if best.is_none_or(|(_, bd)| d < bd) {
            best = Some((c, d));
        }
    }
    best.map(|(c, _)| c)
}

/// The Damerau-Levenshtein distance (optimal string alignment) of two strings, in characters (`editDistance`).
fn edit_distance(a: &str, b: &str) -> usize {
    let ra: Vec<char> = a.chars().collect();
    let rb: Vec<char> = b.chars().collect();
    let mut d = vec![vec![0usize; rb.len() + 1]; ra.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=ra.len() {
        for j in 1..=rb.len() {
            let cost = usize::from(ra[i - 1] != rb[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && ra[i - 1] == rb[j - 2] && ra[i - 2] == rb[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[ra.len()][rb.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_of_the_generated_table() {
        let shapes = payload_shapes();
        assert_eq!(shapes.len(), EVENT_PAYLOADS.len());
        for (name, s) in shapes {
            assert!(s.props.is_some(), "payload of {name} is not an object");
        }
        assert!(Arc::ptr_eq(&shapes["pull_request_target"], &shapes["pull_request"]));
        let issues = &shapes["issues"];
        let issue = issues.props.as_ref().unwrap()["issue"].as_ref().unwrap();
        assert!(issue.props.as_ref().unwrap().contains_key("title"));
    }

    #[test]
    fn union_of_shapes() {
        let mut loader = PayloadLoader { objects: HashMap::new() };
        let a = Some(PayloadParser::new("{a, b:{x}, c:[{y}], d:{z}}", &mut loader).shape());
        let b = Some(PayloadParser::new("{b:{w}, c:[{v}], d, e}", &mut loader).shape());
        let u = union_payload_shapes(&a, &b).unwrap();
        let props = u.props.as_ref().unwrap();
        let mut keys: Vec<_> = props.keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["a", "b", "c", "d", "e"]);
        let b_props = props["b"].as_ref().unwrap().props.as_ref().unwrap();
        assert!(b_props.contains_key("x") && b_props.contains_key("w"));
        let c = props["c"].as_ref().unwrap();
        assert!(c.array);
        let c_props = c.elem.as_ref().unwrap().props.as_ref().unwrap();
        assert!(c_props.contains_key("y") && c_props.contains_key("v"));
        assert!(props["d"].is_none(), "a value which is not known in one of them is not known");
    }

    #[test]
    fn did_you_mean_like_go() {
        assert_eq!(did_you_mean("pul_request", &["pull_request", "push"]), Some("pull_request"));
        assert_eq!(did_you_mean("titel", &["title", "body"]), Some("title"));
        assert_eq!(did_you_mean("ref", &["ref_name", "sha"]), Some("ref_name"));
        assert_eq!(did_you_mean("zzzzzz", &["title", "body"]), None);
        assert_eq!(edit_distance("ab", "ba"), 1);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
    }
}
