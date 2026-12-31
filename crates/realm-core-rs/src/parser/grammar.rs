//! The parser of query strings: the tables that bison makes of `query_bison.yy`, the loop that uses them, and what each
//! rule makes of its parts.

use super::bison_tables::*;
use super::lexer::Lexer;
use super::syntax::*;
use crate::error::Error;

/// Where the grammar needs the value of an argument.
pub(crate) trait GrammarArguments {
    /// The number for text like `$0`.
    fn coordinate(&self, argument: &[u8]) -> Result<f64, Error>;
    /// The index or key for text like `$0`.
    fn path_item(&self, argument: &[u8]) -> Result<PathItem, Error>;
}

/// Why a query string has no syntax tree.
pub(crate) enum ParseError {
    Syntax(SyntaxError),
    /// The value of an argument cannot be used there.
    Argument(Error),
}

impl From<SyntaxError> for ParseError {
    fn from(error: SyntaxError) -> Self {
        ParseError::Syntax(error)
    }
}

impl From<Error> for ParseError {
    fn from(error: Error) -> Self {
        ParseError::Argument(error)
    }
}

pub(crate) struct ParsedQuery {
    pub(crate) tree: Tree,
    pub(crate) condition: ConditionId,
    pub(crate) clauses: Vec<Clause>,
}

/// What a rule makes, or a token.
enum Value {
    /// The text of a token.
    Text(Vec<u8>),
    Condition(ConditionId),
    Expr(ExprId),
    Constant(Constant),
    List(List),
    Path(Path),
    Property(Box<Property>),
    PostOp(Option<PostOp>),
    AggregateOp(AggregateOp),
    Quantifier(Quantifier),
    CompareOp(CompareOp),
    Coordinate(f64),
    Point(Point),
    Ring(Vec<Point>),
    Rings(Vec<Vec<Point>>),
    Area(Area),
    Clauses(Vec<Clause>),
    Clause(Clause),
    SortPaths(Vec<(Path, bool)>),
    Paths(Vec<Path>),
    IsAscending(bool),
}

/// The values of the parts of a rule.
struct Parts(std::vec::IntoIter<Value>);

/// A function that takes the next value, which the rule says has this type.
macro_rules! parts {
    ($($name:ident: $variant:ident -> $type:ty;)*) => {
        impl Parts {
            $(fn $name(&mut self) -> $type {
                match self.0.next() {
                    Some(Value::$variant(value)) => value,
                    _ => unreachable!("the rule has another part here"),
                }
            })*
        }
    };
}
parts! {
    text: Text -> Vec<u8>;
    condition: Condition -> ConditionId;
    expr: Expr -> ExprId;
    constant: Constant -> Constant;
    list: List -> List;
    path: Path -> Path;
    property: Property -> Box<Property>;
    post_op: PostOp -> Option<PostOp>;
    aggregate_op: AggregateOp -> AggregateOp;
    quantifier: Quantifier -> Quantifier;
    compare_op: CompareOp -> CompareOp;
    coordinate: Coordinate -> f64;
    point: Point -> Point;
    ring: Ring -> Vec<Point>;
    rings: Rings -> Vec<Vec<Point>>;
    area: Area -> Area;
    clauses: Clauses -> Vec<Clause>;
    clause: Clause -> Clause;
    sort_paths: SortPaths -> Vec<(Path, bool)>;
    paths: Paths -> Vec<Path>;
    is_ascending: IsAscending -> bool;
}

impl Parts {
    /// Passes over the next value, a token that is always the same.
    fn skip(&mut self) -> &mut Self {
        self.0.next();
        self
    }
}

/// The text between the quotes.
fn unquote(text: &[u8]) -> Vec<u8> {
    // The text of a string that has a NUL ends there, so its last quote is missing.
    text.get(1..text.len().max(2) - 1).unwrap_or_default().to_vec()
}

struct Parser<'a> {
    arguments: &'a dyn GrammarArguments,
    tree: Tree,
    /// What the whole text is, once that is known.
    result: Option<(ConditionId, Vec<Clause>)>,
}

/// Makes the syntax tree of a query string.
pub(crate) fn parse(text: &[u8], arguments: &dyn GrammarArguments) -> Result<ParsedQuery, ParseError> {
    let mut parser = Parser { arguments, tree: Tree::default(), result: None };
    let mut lexer = Lexer::new(text);
    let mut stack: Vec<(usize, Value)> = Vec::new();
    let mut state = 0;
    let mut token = None;
    while state != YYFINAL {
        let row = YYPACT[state];
        if row != YYPACT_NINF {
            let next = match &mut token {
                Some(next) => next,
                None => token.insert(lexer.next()?),
            };
            if let Some(shifted) = entry(row, next.kind) {
                stack.push((state, Value::Text(std::mem::take(&mut next.text))));
                state = shifted;
                token = None;
                continue;
            }
        }
        let rule = usize::from(YYDEFACT[state]);
        if rule == 0 {
            return Err(unexpected(state, token.map(|token| token.kind)).into());
        }
        let first = stack.len() - YYR2[rule] as usize;
        // Each entry has the state before its value.
        let before = stack.get(first).map_or(state, |(state, _)| *state);
        let parts: Vec<Value> = stack.drain(first..).map(|(_, value)| value).collect();
        let value = parser.reduce(rule, Parts(parts.into_iter()))?;
        stack.push((before, value));
        let symbol = YYR1[rule] as usize - YYNTOKENS;
        state = entry(YYPGOTO[symbol], before).unwrap_or(usize::from(YYDEFGOTO[symbol]));
    }
    let (condition, clauses) = parser.result.expect("the last rule sets the result");
    Ok(ParsedQuery { tree: parser.tree, condition, clauses })
}

/// The entry of `YYTABLE` for a column of the row that starts at `row`, if there is one.
fn entry(row: i16, column: usize) -> Option<usize> {
    let ndx = usize::try_from(isize::from(row) + column as isize).ok()?;
    (usize::try_from(*YYCHECK.get(ndx)?) == Ok(column)).then(|| usize::from(YYTABLE[ndx]))
}

/// The error for a token that no rule has in this state.
fn unexpected(state: usize, token: Option<usize>) -> SyntaxError {
    /// More tokens than this are not in the message.
    const MAX_EXPECTED: usize = 4;
    let mut message = "syntax error".to_owned();
    if let Some(token) = token {
        message += ", unexpected ";
        message += SYMBOL_NAMES[token];
        let row = YYPACT[state];
        // 1 is the symbol for an error.
        let is_expected = |token: &usize| row != YYPACT_NINF && *token != 1 && entry(row, *token).is_some();
        let expected: Vec<&str> = (0..YYNTOKENS).filter(is_expected).map(|token| SYMBOL_NAMES[token]).collect();
        if (1..=MAX_EXPECTED).contains(&expected.len()) {
            message += ", expecting ";
            message += &expected.join(" or ");
        }
    }
    SyntaxError(message.into())
}

impl Parser<'_> {
    fn condition(&mut self, condition: Condition) -> Value {
        Value::Condition(self.tree.add_condition(condition))
    }

    fn expr(&mut self, expr: Expr) -> Value {
        Value::Expr(self.tree.add_expr(expr))
    }

    /// The value of the rule with this number in `query_bison.yy`.
    fn reduce(&mut self, rule: usize, mut parts: Parts) -> Result<Value, ParseError> {
        let p = &mut parts;
        let constant = |r#type, text| Value::Constant(Constant::new(r#type, text));
        Ok(match rule {
            // final: query post_query
            2 => {
                let result = (p.condition(), p.clauses());
                self.result = Some(result);
                Value::Text(Vec::new())
            }

            // query
            3 | 8 => Value::Condition(p.condition()),
            4 => {
                let children = vec![p.condition(), p.skip().condition()];
                self.condition(Condition::Or(children))
            }
            5 => {
                let children = vec![p.condition(), p.skip().condition()];
                self.condition(Condition::And(children))
            }
            6 => {
                let child = p.skip().condition();
                self.condition(Condition::Not(child))
            }
            7 => Value::Condition(p.skip().condition()),

            // compare
            9 => {
                let (left, op, right) = (p.expr(), p.compare_op(), p.expr());
                self.condition(Condition::Equality(Comparison { left, op, right, case_sensitive: true }))
            }
            10 => {
                let (left, op, right) = (p.expr(), p.compare_op(), p.skip().expr());
                self.condition(Condition::Equality(Comparison { left, op, right, case_sensitive: false }))
            }
            11 => {
                let (left, op, right) = (p.expr(), p.compare_op(), p.expr());
                self.condition(Condition::Relational(Comparison { left, op, right, case_sensitive: true }))
            }
            12 => {
                let (left, op, right) = (p.expr(), p.compare_op(), p.expr());
                self.condition(Condition::StringOp(Comparison { left, op, right, case_sensitive: true }))
            }
            13 => {
                let (left, op, right) = (p.expr(), CompareOp::Text, p.skip().expr());
                self.condition(Condition::StringOp(Comparison { left, op, right, case_sensitive: true }))
            }
            14 => {
                let (left, op, right) = (p.expr(), p.compare_op(), p.skip().expr());
                self.condition(Condition::StringOp(Comparison { left, op, right, case_sensitive: false }))
            }
            15 => {
                let (property, limits) = (p.expr(), p.skip().list());
                let limits = <[Constant; 2]>::try_from(limits.elements).ok();
                let limits = limits.map(|limits| limits.map(|limit| self.tree.add_expr(Expr::Constant(limit))));
                self.condition(Condition::Between { property, limits })
            }
            16 => {
                let (property, area) = (p.property(), p.skip().area());
                self.condition(Condition::GeoWithin { property, area })
            }
            17 => {
                let (property, area) = (p.property(), Area::Argument(p.skip().text()));
                self.condition(Condition::GeoWithin { property, area })
            }

            // expr
            18 => Value::Expr(p.expr()),
            19 => Value::Expr(p.skip().expr()),
            20..=23 => {
                let op = b"*/+-"[rule - 20];
                let (left, right) = (p.expr(), p.skip().expr());
                self.expr(Expr::Operation { op, left, right })
            }

            // value
            24 => self.expr(Expr::Constant(p.constant())),
            25 => self.expr(Expr::Property(p.property())),
            26 => self.expr(Expr::List(p.list())),
            27 | 28 => Value::Expr(p.expr()),

            // prop
            29 => {
                let mut property = Property::new(p.path(), None);
                property.post_op = p.post_op();
                Value::Property(property.into())
            }
            30 => {
                let quantifier = p.quantifier();
                let mut property = Property::new(p.path(), Some(quantifier));
                property.post_op = p.post_op();
                Value::Property(property.into())
            }

            // aggregate
            31 => {
                let (property, op) = (Property::new(p.path(), None).into(), p.aggregate_op());
                let name = p.skip().text();
                self.expr(Expr::LinkAggregate { property, op, name })
            }
            32 => {
                let (property, op) = (Property::new(p.path(), None).into(), p.aggregate_op());
                self.expr(Expr::ListAggregate { property, op })
            }

            // simple_prop
            33 => Value::Property(Property::new(p.path(), None).into()),

            // subquery: SUBQUERY '(' simple_prop ',' id ',' query ')' '.' SIZE
            34 => {
                let property = p.skip().skip().property();
                let variable = p.skip().text();
                let condition = p.skip().condition();
                self.expr(Expr::Subquery { property, variable, condition })
            }

            // coordinate
            35 => Value::Coordinate(parse_double(&p.text())),
            36 => Value::Coordinate(parse_integer(&p.text()) as f64),
            37 => Value::Coordinate(self.arguments.coordinate(&p.text())?),

            // geopoint
            38 => {
                let (longitude, latitude) = (p.skip().coordinate(), p.skip().coordinate());
                Value::Point(Point { longitude, latitude, altitude: None })
            }
            39 => {
                let (longitude, latitude) = (p.skip().coordinate(), p.skip().coordinate());
                let altitude = Some(parse_double(&p.skip().text()));
                Value::Point(Point { longitude, latitude, altitude })
            }

            // geoloop_content, geoloop
            40 => Value::Ring(vec![p.point()]),
            41 => {
                let mut ring = p.ring();
                ring.push(p.skip().point());
                Value::Ring(ring)
            }
            42 => Value::Ring(p.skip().ring()),

            // geopoly_content
            43 => Value::Rings(vec![p.ring()]),
            44 => {
                let mut rings = p.rings();
                rings.push(p.skip().ring());
                Value::Rings(rings)
            }

            // geospatial
            45 => Value::Area(Area::Box(p.skip().skip().point(), p.skip().point())),
            46 => Value::Area(Area::Circle(p.skip().skip().point(), p.skip().coordinate())),
            47 => Value::Area(Area::Polygon(p.skip().skip().rings())),

            // post_query
            48 => Value::Clauses(Vec::new()),
            49..=51 => {
                let mut clauses = p.clauses();
                clauses.push(p.clause());
                Value::Clauses(clauses)
            }

            // distinct, distinct_param
            52 => Value::Clause(Clause::Distinct(p.skip().skip().paths())),
            53 => Value::Paths(vec![p.path()]),
            54 => {
                let mut paths = p.paths();
                paths.push(p.skip().path());
                Value::Paths(paths)
            }

            // sort, sort_param
            55 => Value::Clause(Clause::Sort(p.skip().skip().sort_paths())),
            56 => Value::SortPaths(vec![(p.path(), p.is_ascending())]),
            57 => {
                let mut paths = p.sort_paths();
                paths.push((p.skip().path(), p.is_ascending()));
                Value::SortPaths(paths)
            }

            // limit, direction
            58 => Value::Clause(Clause::Limit(parse_integer(&p.skip().skip().text()) as usize)),
            59 => Value::IsAscending(true),
            60 => Value::IsAscending(false),

            // list, list_content
            61 => Value::List(p.skip().list()),
            62 => {
                let quantifier = Some(p.quantifier());
                Value::List(List { quantifier, ..p.skip().list() })
            }
            63 => Value::List(List { elements: vec![p.constant()], quantifier: None }),
            64 => Value::List(List::default()),
            65 => {
                let mut list = p.list();
                list.elements.push(p.skip().constant());
                Value::List(list)
            }

            // constant, primary_key
            66 => Value::Constant(p.constant()),
            67 => constant(ConstantType::Infinity, p.text()),
            68 => constant(ConstantType::Nan, p.text()),
            69 => constant(ConstantType::StringBase64, p.text()),
            70 => constant(ConstantType::Float, p.text()),
            71 => constant(ConstantType::Timestamp, p.text()),
            72 => constant(ConstantType::Link, p.text()),
            73 => constant(ConstantType::TypedLink, p.text()),
            74 => constant(ConstantType::True, Vec::new()),
            75 => constant(ConstantType::False, Vec::new()),
            76 => constant(ConstantType::Null, Vec::new()),
            77 => {
                let quantifier = Some(p.quantifier());
                Value::Constant(Constant { quantifier, ..Constant::new(ConstantType::Argument, p.text()) })
            }
            78 => {
                let target_table = Some(unquote(&p.skip().skip().text()));
                Value::Constant(Constant { target_table, ..p.skip().constant() })
            }
            79 => constant(ConstantType::Binary, p.skip().skip().text()),
            80 => constant(ConstantType::BinaryBase64, p.skip().skip().text()),
            81 | 82 => constant(ConstantType::Number, p.text()),
            83 => constant(ConstantType::String, p.text()),
            84 => constant(ConstantType::Uuid, p.text()),
            85 => constant(ConstantType::ObjectId, p.text()),
            86 => constant(ConstantType::Argument, p.text()),

            // boolexpr
            87 => self.condition(Condition::TrueOrFalse(true)),
            88 => self.condition(Condition::TrueOrFalse(false)),

            // comp_type
            89 => Value::Quantifier(Quantifier::Any),
            90 => Value::Quantifier(Quantifier::All),
            91 => Value::Quantifier(Quantifier::None),

            // post_op
            92 => Value::PostOp(None),
            93..=95 => Value::PostOp(Some(PostOp { is_size: rule != 95, name: p.skip().text() })),

            // aggr_op
            96 => Value::AggregateOp(AggregateOp::Max),
            97 => Value::AggregateOp(AggregateOp::Min),
            98 => Value::AggregateOp(AggregateOp::Sum),
            99 => Value::AggregateOp(AggregateOp::Avg),

            // equality, relational, stringop
            100 => Value::CompareOp(CompareOp::Equal),
            101 => Value::CompareOp(CompareOp::NotEqual),
            102 => Value::CompareOp(CompareOp::In),
            103 => Value::CompareOp(CompareOp::Less),
            104 => Value::CompareOp(CompareOp::LessEqual),
            105 => Value::CompareOp(CompareOp::Greater),
            106 => Value::CompareOp(CompareOp::GreaterEqual),
            107 => Value::CompareOp(CompareOp::BeginsWith),
            108 => Value::CompareOp(CompareOp::EndsWith),
            109 => Value::CompareOp(CompareOp::Contains),
            110 => Value::CompareOp(CompareOp::Like),

            // path
            111 => {
                let mut path = Path::default();
                path.add(PathItem::Key(p.text()))?;
                Value::Path(path)
            }
            112 => Value::Path(Path::of_argument(p.text())),
            113..=119 => {
                let mut path = p.path();
                let p = p.skip();
                let item = match rule {
                    113 => PathItem::Key(p.text()),
                    114 => PathItem::Index(parse_integer(&p.text()) as usize),
                    115 => PathItem::Index(0),
                    116 => PathItem::Index(usize::MAX),
                    117 => PathItem::All,
                    118 => PathItem::Key(unquote(&p.text())),
                    _ => self.arguments.path_item(&p.text())?,
                };
                path.add(item)?;
                Value::Path(path)
            }

            // id
            121 => Value::Text(b"@links".into()),
            120 | 122..=138 => Value::Text(p.text()),

            _ => unreachable!("the grammar has no other rules"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoArguments;
    impl GrammarArguments for NoArguments {
        fn coordinate(&self, _: &[u8]) -> Result<f64, Error> {
            Ok(1.5)
        }
        fn path_item(&self, _: &[u8]) -> Result<PathItem, Error> {
            Ok(PathItem::Index(3))
        }
    }

    fn parse(text: &str) -> Result<ParsedQuery, String> {
        super::parse(text.as_bytes(), &NoArguments).map_err(|error| match error {
            ParseError::Syntax(error) => String::from_utf8(error.0).unwrap(),
            ParseError::Argument(error) => panic!("{error:?}"),
        })
    }

    /// The query as text with a parenthesis around each part.
    fn show(tree: &mut Tree, id: ConditionId) -> String {
        match tree.take_condition(id) {
            Condition::And(children) => format!("({} && {})", show(tree, children[0]), show(tree, children[1])),
            Condition::Or(children) => format!("({} || {})", show(tree, children[0]), show(tree, children[1])),
            Condition::Not(child) => format!("!{}", show(tree, child)),
            Condition::TrueOrFalse(value) => value.to_string(),
            Condition::Equality(Comparison { left, op, right, .. }) => {
                format!("({} {} {})", show_expr(tree, left), String::from_utf8_lossy(op.text()), show_expr(tree, right))
            }
            _ => "?".into(),
        }
    }

    fn show_expr(tree: &mut Tree, id: ExprId) -> String {
        match tree.take_expr(id) {
            Expr::Constant(constant) => String::from_utf8(constant.text).unwrap(),
            Expr::Property(property) => format!("{:?}", property.path.items.len()),
            Expr::Operation { op, left, right } => {
                format!("({}{}{})", show_expr(tree, left), char::from(op), show_expr(tree, right))
            }
            _ => "?".into(),
        }
    }

    fn shown(text: &str) -> String {
        let mut query = parse(text).unwrap_or_else(|error| panic!("{text}: {error}"));
        show(&mut query.tree, query.condition)
    }

    #[test]
    fn operators_have_an_order() {
        assert_eq!(shown("TRUEPREDICATE OR FALSEPREDICATE AND !TRUEPREDICATE"), "(true || (false && !true))");
        assert_eq!(shown("a.b.c == 1 + 2 * 3 - 4"), "(3 = ((1+(2*3))-4))");
        assert_eq!(shown("a[0][*]['k'][$0] != (1)"), "(5 != 1)");
    }

    #[test]
    fn clauses_keep_their_order() {
        let query = parse("TRUEPREDICATE SORT(a ASC, b.c DESC) LIMIT(0x10) DISTINCT(a)");
        assert!(query.is_err()); // A hexadecimal number is not a limit.
        let query = parse("TRUEPREDICATE SORT(a ASC, b.c DESC) LIMIT(16) DISTINCT(a)").unwrap();
        let [Clause::Sort(paths), Clause::Limit(16), Clause::Distinct(_)] = &query.clauses[..] else { panic!() };
        assert_eq!(paths.iter().map(|(path, up)| (path.items.len(), *up)).collect::<Vec<_>>(), [(1, true), (2, false)]);
    }

    #[test]
    fn areas_have_points() {
        let mut query = parse("a GEOWITHIN GEOPOLYGON({[1.0, 2], [$0, 4, 5.0]}, {[0, 0]})").unwrap();
        let Condition::GeoWithin { area: Area::Polygon(rings), .. } = query.tree.condition(query.condition) else { panic!() };
        assert_eq!(rings.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(rings[0][1], Point { longitude: 1.5, latitude: 4., altitude: Some(5.) });
    }

    #[test]
    fn errors_say_what_is_expected() {
        let error = |text| parse(text).err().unwrap();
        assert_eq!(error("a =="), "syntax error, unexpected end of file");
        assert_eq!(error("TRUEPREDICATE LIMIT(a)"), "syntax error, unexpected identifier, expecting natural0");
        assert_eq!(error("a == #"), "invalid character: #");
        assert_eq!(error("@links[0] == 1"), "An ID must follow @links");
        assert_eq!(
            error("a GEOWITHIN GEOBOX([1.0, 2.0], [3.0 4.0])"),
            "syntax error, unexpected float, expecting ','"
        );
    }
}
