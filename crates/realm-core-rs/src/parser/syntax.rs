//! The syntax tree of a query string. The grammar makes it, and the driver makes a `Query` of it.
//!
//! The conditions and expressions are in two lists of the tree and refer to each other by index, so that a long query
//! does not need a deep stack to be destroyed.

/// What is wrong with a query string.
#[derive(PartialEq, Debug)]
pub(crate) struct SyntaxError(pub(crate) Vec<u8>);

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ConditionId(usize);
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ExprId(usize);

#[derive(Default)]
pub(crate) struct Tree {
    conditions: Vec<Condition>,
    exprs: Vec<Expr>,
}

impl Tree {
    pub(crate) fn add_condition(&mut self, condition: Condition) -> ConditionId {
        self.conditions.push(condition);
        ConditionId(self.conditions.len() - 1)
    }

    pub(crate) fn add_expr(&mut self, expr: Expr) -> ExprId {
        self.exprs.push(expr);
        ExprId(self.exprs.len() - 1)
    }

    pub(crate) fn condition(&mut self, id: ConditionId) -> &mut Condition {
        &mut self.conditions[id.0]
    }

    /// Whether the value is in the query string or in an argument.
    pub(crate) fn is_constant(&self, id: ExprId) -> bool {
        match &self.exprs[id.0] {
            Expr::Constant(_) | Expr::List(_) => true,
            Expr::Operation { left, right, .. } => self.is_constant(*left) && self.is_constant(*right),
            _ => false,
        }
    }

    pub(crate) fn is_list(&self, id: ExprId) -> bool {
        match &self.exprs[id.0] {
            Expr::List(_) => true,
            Expr::Operation { left, right, .. } => self.is_list(*left) || self.is_list(*right),
            _ => false,
        }
    }

    /// The quantifier of a property.
    pub(crate) fn quantifier(&self, id: ExprId) -> Option<Quantifier> {
        match &self.exprs[id.0] {
            Expr::Property(property) => property.quantifier,
            _ => None,
        }
    }

    /// Takes the expression out, for a caller that uses the rest of the tree too. [`Tree::put_expr`] puts it back.
    pub(crate) fn take_expr(&mut self, id: ExprId) -> Expr {
        std::mem::replace(&mut self.exprs[id.0], Expr::Taken)
    }

    pub(crate) fn put_expr(&mut self, id: ExprId, expr: Expr) {
        self.exprs[id.0] = expr;
    }

    pub(crate) fn take_condition(&mut self, id: ConditionId) -> Condition {
        std::mem::replace(&mut self.conditions[id.0], Condition::Taken)
    }

    pub(crate) fn put_condition(&mut self, id: ConditionId, condition: Condition) {
        self.conditions[id.0] = condition;
    }

    /// `canonicalize()`: an AND in an AND becomes part of it, and an OR in an OR.
    pub(crate) fn canonicalize(&mut self, root: ConditionId) {
        let mut todo = vec![root];
        while let Some(id) = todo.pop() {
            let mut node = self.take_condition(id);
            let is_and = matches!(node, Condition::And(_));
            if let Condition::And(children) | Condition::Or(children) = &mut node {
                let mut ndx = 0;
                while ndx < children.len() {
                    match self.condition(children[ndx]) {
                        Condition::And(inner) if is_and => {
                            children.extend_from_slice(inner);
                            children.remove(ndx);
                        }
                        Condition::Or(inner) if !is_and => {
                            children.extend_from_slice(inner);
                            children.remove(ndx);
                        }
                        Condition::And(_) | Condition::Or(_) => {
                            todo.push(children[ndx]);
                            ndx += 1;
                        }
                        _ => ndx += 1,
                    }
                }
            }
            self.put_condition(id, node);
        }
    }
}

/// `CompareType`
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum CompareOp {
    Equal,
    NotEqual,
    Greater,
    Less,
    GreaterEqual,
    LessEqual,
    BeginsWith,
    EndsWith,
    Contains,
    Like,
    In,
    Text,
}

impl CompareOp {
    /// `string_for_op(op)`
    pub(crate) fn text(self) -> &'static [u8] {
        match self {
            CompareOp::Equal => b"=",
            CompareOp::NotEqual => b"!=",
            CompareOp::Greater => b">",
            CompareOp::Less => b"<",
            CompareOp::GreaterEqual => b">=",
            CompareOp::LessEqual => b"<=",
            CompareOp::BeginsWith => b"beginswith",
            CompareOp::EndsWith => b"endswith",
            CompareOp::Contains => b"contains",
            CompareOp::Like => b"like",
            CompareOp::In => b"in",
            CompareOp::Text => b"text",
        }
    }
}

/// A part of the query that is true or false for an object.
pub(crate) enum Condition {
    /// It is being visited.
    Taken,
    TrueOrFalse(bool),
    And(Vec<ConditionId>),
    Or(Vec<ConditionId>),
    Not(ConditionId),
    /// `==`, `!=` and `IN`
    Equality(Comparison),
    /// `<`, `<=`, `>` and `>=`
    Relational(Comparison),
    StringOp(Comparison),
    Between {
        property: ExprId,
        /// `None` if the list does not have two elements.
        limits: Option<[ExprId; 2]>,
    },
    GeoWithin { property: Box<Property>, area: Area },
}

#[derive(Clone, Copy)]
pub(crate) struct Comparison {
    pub(crate) left: ExprId,
    pub(crate) op: CompareOp,
    pub(crate) right: ExprId,
    pub(crate) case_sensitive: bool,
}

pub(crate) enum Area {
    Box(Point, Point),
    /// The center, and the radius in radians.
    Circle(Point, f64),
    /// The points of each ring.
    Polygon(Vec<Vec<Point>>),
    /// Text like `$0`.
    Argument(Vec<u8>),
}

/// A place on the earth, in degrees.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Point {
    pub(crate) longitude: f64,
    pub(crate) latitude: f64,
    pub(crate) altitude: Option<f64>,
}

/// `ExpressionComparisonType`: for which values of a list a comparison must be true.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Quantifier {
    Any,
    All,
    None,
}

/// A part of the query that has a value.
pub(crate) enum Expr {
    /// It is being visited.
    Taken,
    Constant(Constant),
    List(List),
    Property(Box<Property>),
    /// The aggregate of a list of values, like `prices.@max`.
    ListAggregate { property: Box<Property>, op: AggregateOp },
    /// The aggregate of a property of linked objects, like `items.@max.price`.
    LinkAggregate { property: Box<Property>, op: AggregateOp, name: Vec<u8> },
    Subquery { property: Box<Property>, variable: Vec<u8>, condition: ConditionId },
    Operation { op: u8, left: ExprId, right: ExprId },
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum AggregateOp {
    Max,
    Min,
    Sum,
    Avg,
}

impl AggregateOp {
    pub(crate) fn text(self) -> &'static [u8] {
        match self {
            AggregateOp::Max => b".@max",
            AggregateOp::Min => b".@min",
            AggregateOp::Sum => b".@sum",
            AggregateOp::Avg => b".@avg",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum ConstantType {
    Number,
    Infinity,
    Nan,
    Float,
    String,
    StringBase64,
    Binary,
    BinaryBase64,
    Timestamp,
    Uuid,
    ObjectId,
    Link,
    TypedLink,
    Null,
    True,
    False,
    Argument,
}

pub(crate) struct Constant {
    pub(crate) r#type: ConstantType,
    pub(crate) text: Vec<u8>,
    /// Only for an argument.
    pub(crate) quantifier: Option<Quantifier>,
    /// The type of the object, if this is its primary key.
    pub(crate) target_table: Option<Vec<u8>>,
}

impl Constant {
    pub(crate) fn new(r#type: ConstantType, text: Vec<u8>) -> Self {
        Constant { r#type, text, quantifier: None, target_table: None }
    }
}

#[derive(Default)]
pub(crate) struct List {
    pub(crate) elements: Vec<Constant>,
    pub(crate) quantifier: Option<Quantifier>,
}

pub(crate) struct Property {
    pub(crate) path: Path,
    pub(crate) quantifier: Option<Quantifier>,
    pub(crate) post_op: Option<PostOp>,
    /// The last name of the path, once it was visited.
    pub(crate) identifier: Vec<u8>,
}

impl Property {
    pub(crate) fn new(mut path: Path, quantifier: Option<Quantifier>) -> Self {
        path.finish();
        Property { path, quantifier, post_op: None, identifier: Vec::new() }
    }
}

/// `.@size`, `.@type` or `[SIZE]`
pub(crate) struct PostOp {
    pub(crate) is_size: bool,
    pub(crate) name: Vec<u8>,
}

#[derive(Clone, PartialEq, Debug)]
pub(crate) enum PathItem {
    Key(Vec<u8>),
    Index(usize),
    /// `[*]`
    All,
}

/// `PathNode`: names and indexes, or an argument that has them.
#[derive(Default)]
pub(crate) struct Path {
    pub(crate) items: Vec<PathItem>,
    /// The text of the argument, like `$K0`. It is empty if there is none.
    pub(crate) argument: Vec<u8>,
    /// `@links`, and the number of names after it so far.
    backlink: Option<(Vec<u8>, usize)>,
}

impl Path {
    pub(crate) fn of_argument(argument: Vec<u8>) -> Self {
        Path { argument, ..Path::default() }
    }

    /// `add_element(item)`: `@links` and the two names after it become one item.
    pub(crate) fn add(&mut self, item: PathItem) -> Result<(), SyntaxError> {
        let Some((mut text, names)) = self.backlink.take() else {
            match item {
                PathItem::Key(key) if key == b"@links" => self.backlink = Some((key, 0)),
                item => self.items.push(item),
            }
            return Ok(());
        };
        let PathItem::Key(key) = item else {
            return Err(SyntaxError(b"An ID must follow @links".into()));
        };
        text.push(b'.');
        text.extend_from_slice(&key);
        if names == 1 {
            self.items.push(PathItem::Key(text));
        } else {
            self.backlink = Some((text, names + 1));
        }
        Ok(())
    }

    /// `finish()`: adds an `@links` that has less than two names after it.
    fn finish(&mut self) {
        if let Some((text, _)) = &self.backlink {
            self.items.push(PathItem::Key(text.clone()));
        }
    }
}

/// `strtoll(text, nullptr, 0)`: the number that the text starts with, which can be decimal, hexadecimal or octal. It is
/// the closest one that fits.
pub(crate) fn parse_integer(text: &[u8]) -> i64 {
    let (is_negative, digits) = match text {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, text),
    };
    let (radix, digits) = match digits {
        [b'0', b'x' | b'X', first, ..] if first.is_ascii_hexdigit() => (16, &digits[2..]),
        [b'0', ..] => (8, digits),
        _ => (10, digits),
    };
    let digits = digits.iter().map_while(|&c| char::from(c).to_digit(radix));
    let value = digits.fold(0, |value: i128, digit| (value * i128::from(radix) + i128::from(digit)).min(1 << 64));
    let value = if is_negative { -value } else { value };
    value.clamp(i64::MIN.into(), i64::MAX.into()) as i64
}

/// `strtod(text, nullptr)`, for a number that the scanner accepts as one with a fraction.
pub(crate) fn parse_double(text: &[u8]) -> f64 {
    parse_float(text.strip_suffix(b"f").unwrap_or(text))
}

/// The number, which must be the whole text.
pub(crate) fn parse_float<T: std::str::FromStr>(text: &[u8]) -> T {
    let number = std::str::from_utf8(text).ok().and_then(|text| text.parse().ok());
    number.expect("the scanner accepts only numbers here")
}

/// `std::skipws`
fn skip_spaces(text: &[u8]) -> &[u8] {
    let spaces = text.iter().take_while(|&&c| c.is_ascii_whitespace() || c == 0x0b).count();
    &text[spaces..]
}

/// `stream >> number`, for an integer: the number that the text starts with. There must be one, and it must fit.
pub(crate) fn read_integer(text: &[u8]) -> Option<i64> {
    let text = skip_spaces(text);
    let sign = usize::from(matches!(text.first(), Some(b'+' | b'-')));
    let digits = text[sign..].iter().take_while(|c| c.is_ascii_digit()).count();
    std::str::from_utf8(&text[..sign + digits]).ok()?.parse().ok()
}

/// `stream >> number`, for a number with a fraction, or one of the texts for infinity and NaN. It must fit.
pub(crate) fn read_float<T: std::str::FromStr + PartialEq + From<f32>>(text: &[u8]) -> Option<T> {
    let number = skip_spaces(text);
    let mut len = usize::from(matches!(number.first(), Some(b'+' | b'-')));
    let (mut has_digit, mut has_point, mut has_exponent) = (false, false, false);
    while let Some(&c) = number.get(len) {
        match c {
            b'0'..=b'9' => has_digit = true,
            b'.' if !has_point && !has_exponent => has_point = true,
            b'e' | b'E' if has_digit && !has_exponent => {
                has_exponent = true;
                len += usize::from(matches!(number.get(len + 1), Some(b'+' | b'-')));
            }
            _ => break,
        }
        len += 1;
    }
    let number = std::str::from_utf8(&number[..len]).ok()?;
    if let Ok(number) = number.parse::<T>() {
        return Some(number).filter(|number| *number != T::from(f32::INFINITY) && *number != T::from(f32::NEG_INFINITY));
    }
    // Rust knows the same names, with any case.
    std::str::from_utf8(text).ok()?.parse().ok()
}

/// One of `SORT(..)`, `DISTINCT(..)` and `LIMIT(..)`.
pub(crate) enum Clause {
    Sort(Vec<(Path, bool)>),
    Distinct(Vec<Path>),
    Limit(usize),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> PathItem {
        PathItem::Key(text.into())
    }

    #[test]
    fn a_backlink_is_one_item() {
        let mut path = Path::default();
        for item in ["@links", "Dog", "owner", "name"] {
            path.add(key(item)).unwrap();
        }
        path.finish();
        assert_eq!(path.items, [key("@links.Dog.owner"), key("name")]);
    }

    #[test]
    fn a_backlink_has_no_index() {
        let mut path = Path::default();
        path.add(key("@links")).unwrap();
        assert!(path.add(PathItem::All).is_err());
    }

    #[test]
    fn a_backlink_without_names_is_an_item() {
        let mut path = Path::default();
        path.add(key("@links")).unwrap();
        path.finish();
        assert_eq!(path.items, [key("@links")]);
    }

    #[test]
    fn integers_are_as_in_c() {
        let cases: [(&[u8], i64); 11] = [
            (b"12", 12),
            (b"-12", -12),
            (b"+7", 7),
            (b"0x1F", 31),
            (b"-0x10", -16),
            (b"017", 15),
            (b"09", 0),
            (b"0", 0),
            (b"9223372036854775808", i64::MAX),
            (b"-99999999999999999999999999999999999999999999", i64::MIN),
            (b"12:3", 12),
        ];
        for (text, value) in cases {
            assert_eq!(parse_integer(text), value);
        }
    }

    #[test]
    fn doubles_are_as_in_c() {
        for (text, value) in [("5.", 5.), (".5", 0.5), ("+1.25e2f", 125.), ("-1f", -1.), ("1e999", f64::INFINITY)] {
            assert_eq!(parse_double(text.as_bytes()), value);
        }
    }

    /// The children of the root as numbers.
    fn canonicalized(build: impl FnOnce(&mut Tree) -> ConditionId) -> Vec<usize> {
        let mut tree = Tree::default();
        let root = build(&mut tree);
        tree.canonicalize(root);
        let (Condition::And(children) | Condition::Or(children)) = tree.condition(root) else { return Vec::new() };
        children.iter().map(|id| id.0).collect()
    }

    #[test]
    fn nested_conditions_of_a_kind_become_one() {
        // ((0 && 1) && 2) && (3 || 4)
        let children = canonicalized(|tree| {
            let leaves: Vec<_> = (0..5).map(|_| tree.add_condition(Condition::TrueOrFalse(true))).collect();
            let first = tree.add_condition(Condition::And(vec![leaves[0], leaves[1]]));
            let second = tree.add_condition(Condition::And(vec![first, leaves[2]]));
            let or = tree.add_condition(Condition::Or(vec![leaves[3], leaves[4]]));
            tree.add_condition(Condition::And(vec![second, or]))
        });
        assert_eq!(children, [7, 2, 0, 1]);
    }

    #[test]
    fn a_stream_reads_the_start_of_the_text() {
        let integers: [(&[u8], Option<i64>); 8] = [
            (b" \x0b12abc", Some(12)),
            (b"+7", Some(7)),
            (b"-08", Some(-8)),
            (b"0x10", Some(0)),
            (b"1.5", Some(1)),
            (b"-", None),
            (b"", None),
            (b"9223372036854775808", None),
        ];
        for (text, value) in integers {
            assert_eq!(read_integer(text), value, "{}", text.escape_ascii());
        }
        let floats: [(&[u8], Option<f64>); 14] = [
            (b" 1.5x", Some(1.5)),
            (b"1.5.5", Some(1.5)),
            (b".5", Some(0.5)),
            (b"5.", Some(5.0)),
            (b"-2e3", Some(-2000.0)),
            (b"1e-1e5", Some(0.1)),
            (b"1e", None),
            (b"1e+", None),
            (b".", None),
            (b".e5", None),
            (b"1e999", None),
            (b"-InFinity", Some(f64::NEG_INFINITY)),
            (b"inf", Some(f64::INFINITY)),
            (b" inf", None),
        ];
        for (text, value) in floats {
            assert_eq!(read_float(text), value, "{}", text.escape_ascii());
        }
        assert!(read_float::<f64>(b"NaN").unwrap().is_nan());
    }
}
