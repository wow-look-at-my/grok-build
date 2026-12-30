//! Strict conditions over a JSON document. A path to a missing key is an error, never null.

use std::collections::BTreeMap;

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Literal(Value),
    List(Vec<Expr>),
    /// `$` or a name, then `.key` and `[index]` steps.
    Path {
        root: String,
        steps: Vec<Step>,
    },
    Not(Box<Expr>),
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        name: String,
        args: Vec<Expr>,
    },
    /// `any(list, x => body)` and its siblings.
    Each {
        name: String,
        list: Box<Expr>,
        param: String,
        body: Box<Expr>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Key(String),
    Index(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    And,
    Or,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ExprError {
    #[error("syntax error at column {column}: {message}")]
    Syntax { column: usize, message: String },
    #[error("{0}")]
    Schema(String),
}

fn schema<T>(message: String) -> Result<T, ExprError> {
    Err(ExprError::Schema(message))
}

pub fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// One line that names the keys of an object, or the keys of the first element of an array.
pub fn describe_shape(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let keys: Vec<&str> = map.keys().map(String::as_str).collect();
            format!("object with keys [{}]", keys.join(", "))
        }
        Value::Array(items) => match items.first() {
            Some(first) => format!("array({}) of {}", items.len(), describe_shape(first)),
            None => "array(0)".to_string(),
        },
        other => type_name(other).to_string(),
    }
}

// Lexer

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Num(f64),
    Dollar,
    Dot,
    Comma,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Arrow,
    Bang,
    AndAnd,
    OrOr,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
}

fn lex(source: &str) -> Result<Vec<(Tok, usize)>, ExprError> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let syntax = |column: usize, message: &str| ExprError::Syntax {
        column: column + 1,
        message: message.to_string(),
    };
    while let Some(&c) = chars.get(i) {
        let start = i;
        let next = chars.get(i + 1).copied();
        let (tok, len) = match c {
            c if c.is_whitespace() => {
                i += 1;
                continue;
            }
            '$' => (Tok::Dollar, 1),
            '.' => (Tok::Dot, 1),
            ',' => (Tok::Comma, 1),
            '(' => (Tok::LParen, 1),
            ')' => (Tok::RParen, 1),
            '[' => (Tok::LBracket, 1),
            ']' => (Tok::RBracket, 1),
            '=' if next == Some('>') => (Tok::Arrow, 2),
            '=' if next == Some('=') => (Tok::EqEq, 2),
            '!' if next == Some('=') => (Tok::NotEq, 2),
            '!' => (Tok::Bang, 1),
            '&' if next == Some('&') => (Tok::AndAnd, 2),
            '|' if next == Some('|') => (Tok::OrOr, 2),
            '<' if next == Some('=') => (Tok::Le, 2),
            '<' => (Tok::Lt, 1),
            '>' if next == Some('=') => (Tok::Ge, 2),
            '>' => (Tok::Gt, 1),
            '\'' | '"' => {
                let mut text = String::new();
                let mut j = i + 1;
                loop {
                    match chars.get(j) {
                        None => return Err(syntax(start, "string has no closing quote")),
                        Some(&q) if q == c => break,
                        Some('\\') => {
                            let Some(&escaped) = chars.get(j + 1) else {
                                return Err(syntax(start, "string has no closing quote"));
                            };
                            text.push(escaped);
                            j += 2;
                        }
                        Some(&other) => {
                            text.push(other);
                            j += 1;
                        }
                    }
                }
                (Tok::Str(text), j + 1 - i)
            }
            c if c.is_ascii_digit() || (c == '-' && next.is_some_and(|n| n.is_ascii_digit())) => {
                let mut j = i + 1;
                while chars
                    .get(j)
                    .is_some_and(|d| d.is_ascii_digit() || *d == '.')
                {
                    j += 1;
                }
                let text: String = chars.get(i..j).unwrap_or_default().iter().collect();
                let number = text
                    .parse::<f64>()
                    .map_err(|_| syntax(start, "bad number"))?;
                (Tok::Num(number), j - i)
            }
            c if c.is_alphabetic() || c == '_' => {
                let mut j = i + 1;
                while chars
                    .get(j)
                    .is_some_and(|d| d.is_alphanumeric() || *d == '_')
                {
                    j += 1;
                }
                let text: String = chars.get(i..j).unwrap_or_default().iter().collect();
                (Tok::Ident(text), j - i)
            }
            other => return Err(syntax(start, &format!("unexpected character '{other}'"))),
        };
        out.push((tok, start));
        i += len;
    }
    Ok(out)
}

// Parser

const EACH_FUNCTIONS: [&str; 4] = ["any", "all", "count", "map"];
const PLAIN_FUNCTIONS: [(&str, usize); 3] = [("len", 1), ("has", 2), ("matches", 2)];

struct Parser {
    toks: Vec<(Tok, usize)>,
    pos: usize,
    end: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos).map(|(t, _)| t)
    }

    fn column(&self) -> usize {
        self.toks.get(self.pos).map_or(self.end, |(_, c)| *c) + 1
    }

    fn fail<T>(&self, message: impl Into<String>) -> Result<T, ExprError> {
        Err(ExprError::Syntax {
            column: self.column(),
            message: message.into(),
        })
    }

    fn eat(&mut self, tok: &Tok) -> bool {
        if self.peek() == Some(tok) {
            self.pos += 1;
            return true;
        }
        false
    }

    fn expect(&mut self, tok: &Tok, what: &str) -> Result<(), ExprError> {
        if self.eat(tok) {
            return Ok(());
        }
        self.fail(format!("expected {what}"))
    }

    fn or(&mut self) -> Result<Expr, ExprError> {
        let mut left = self.and()?;
        while self.eat(&Tok::OrOr) {
            let right = self.and()?;
            left = Expr::Binary {
                op: BinOp::Or,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Expr, ExprError> {
        let mut left = self.not()?;
        while self.eat(&Tok::AndAnd) {
            let right = self.not()?;
            left = Expr::Binary {
                op: BinOp::And,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn not(&mut self) -> Result<Expr, ExprError> {
        if self.eat(&Tok::Bang) {
            return Ok(Expr::Not(Box::new(self.not()?)));
        }
        self.comparison()
    }

    fn comparison(&mut self) -> Result<Expr, ExprError> {
        let left = self.primary()?;
        let op = match self.peek() {
            Some(Tok::EqEq) => BinOp::Eq,
            Some(Tok::NotEq) => BinOp::Ne,
            Some(Tok::Lt) => BinOp::Lt,
            Some(Tok::Le) => BinOp::Le,
            Some(Tok::Gt) => BinOp::Gt,
            Some(Tok::Ge) => BinOp::Ge,
            Some(Tok::Ident(word)) if word == "in" => BinOp::In,
            _ => return Ok(left),
        };
        self.pos += 1;
        let right = self.primary()?;
        Ok(Expr::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        })
    }

    fn primary(&mut self) -> Result<Expr, ExprError> {
        let Some(tok) = self.peek().cloned() else {
            return self.fail("expected a value");
        };
        match tok {
            Tok::Str(text) => {
                self.pos += 1;
                Ok(Expr::Literal(Value::String(text)))
            }
            Tok::Num(number) => {
                self.pos += 1;
                Ok(Expr::Literal(number_value(number)))
            }
            Tok::LParen => {
                self.pos += 1;
                let inner = self.or()?;
                self.expect(&Tok::RParen, "')'")?;
                Ok(inner)
            }
            Tok::LBracket => {
                self.pos += 1;
                let mut items = Vec::new();
                if !self.eat(&Tok::RBracket) {
                    loop {
                        items.push(self.or()?);
                        if self.eat(&Tok::RBracket) {
                            break;
                        }
                        self.expect(&Tok::Comma, "',' or ']'")?;
                    }
                }
                Ok(Expr::List(items))
            }
            Tok::Dollar => {
                self.pos += 1;
                self.path("$".to_string())
            }
            Tok::Ident(word) => {
                self.pos += 1;
                match word.as_str() {
                    "true" => return Ok(Expr::Literal(Value::Bool(true))),
                    "false" => return Ok(Expr::Literal(Value::Bool(false))),
                    "null" => return Ok(Expr::Literal(Value::Null)),
                    _ => {}
                }
                if self.peek() == Some(&Tok::LParen) {
                    return self.call(word);
                }
                self.path(word)
            }
            _ => self.fail("expected a value"),
        }
    }

    fn path(&mut self, root: String) -> Result<Expr, ExprError> {
        let mut steps = Vec::new();
        loop {
            if self.eat(&Tok::Dot) {
                let Some(Tok::Ident(key)) = self.peek().cloned() else {
                    return self.fail("expected a key after '.'");
                };
                self.pos += 1;
                steps.push(Step::Key(key));
                continue;
            }
            if self.eat(&Tok::LBracket) {
                match self.peek().cloned() {
                    Some(Tok::Num(n)) if n >= 0.0 && n.fract() == 0.0 => {
                        steps.push(Step::Index(n as usize));
                    }
                    Some(Tok::Str(key)) => steps.push(Step::Key(key)),
                    _ => return self.fail("expected an index or a quoted key"),
                }
                self.pos += 1;
                self.expect(&Tok::RBracket, "']'")?;
                continue;
            }
            return Ok(Expr::Path { root, steps });
        }
    }

    fn call(&mut self, name: String) -> Result<Expr, ExprError> {
        self.expect(&Tok::LParen, "'('")?;
        if EACH_FUNCTIONS.contains(&name.as_str()) {
            let list = self.or()?;
            self.expect(&Tok::Comma, "','")?;
            let Some(Tok::Ident(param)) = self.peek().cloned() else {
                return self.fail(format!("{name} takes a list and `item => condition`"));
            };
            self.pos += 1;
            self.expect(&Tok::Arrow, "'=>'")?;
            let body = self.or()?;
            self.expect(&Tok::RParen, "')'")?;
            return Ok(Expr::Each {
                name,
                list: Box::new(list),
                param,
                body: Box::new(body),
            });
        }
        let Some((_, arity)) = PLAIN_FUNCTIONS.iter().find(|(n, _)| *n == name) else {
            return self.fail(format!(
                "unknown function '{name}'. Functions: any, all, count, map, len, has, matches"
            ));
        };
        let mut args = Vec::new();
        if !self.eat(&Tok::RParen) {
            loop {
                args.push(self.or()?);
                if self.eat(&Tok::RParen) {
                    break;
                }
                self.expect(&Tok::Comma, "',' or ')'")?;
            }
        }
        if args.len() != *arity {
            return self.fail(format!("{name} takes {arity} argument(s)"));
        }
        Ok(Expr::Call { name, args })
    }
}

fn number_value(number: f64) -> Value {
    if number.fract() == 0.0 && number.abs() < 9.0e15 {
        return Value::from(number as i64);
    }
    serde_json::Number::from_f64(number).map_or(Value::Null, Value::Number)
}

pub fn parse(source: &str) -> Result<Expr, ExprError> {
    let toks = lex(source)?;
    let mut parser = Parser {
        toks,
        pos: 0,
        end: source.chars().count(),
    };
    let expr = parser.or()?;
    if parser.peek().is_some() {
        return parser.fail("unexpected text after the expression");
    }
    Ok(expr)
}

// Evaluator

/// The names an expression can read: `$` is the document, the rest are `extract` results.
pub type Scope = BTreeMap<String, Value>;

fn render_path(root: &str, steps: &[Step]) -> String {
    let mut out = root.to_string();
    for step in steps {
        match step {
            Step::Key(key) => {
                out.push('.');
                out.push_str(key);
            }
            Step::Index(index) => out.push_str(&format!("[{index}]")),
        }
    }
    out
}

fn as_bool(value: &Value, what: &str) -> Result<bool, ExprError> {
    match value {
        Value::Bool(b) => Ok(*b),
        other => schema(format!(
            "{what} is a {}, and a condition needs true or false",
            type_name(other)
        )),
    }
}

fn numbers(left: &Value, right: &Value) -> Option<(f64, f64)> {
    Some((left.as_f64()?, right.as_f64()?))
}

fn loose_eq(left: &Value, right: &Value) -> bool {
    match numbers(left, right) {
        Some((a, b)) => a == b,
        None => left == right,
    }
}

fn order(left: &Value, right: &Value) -> Result<std::cmp::Ordering, ExprError> {
    if let Some((a, b)) = numbers(left, right)
        && let Some(ordering) = a.partial_cmp(&b)
    {
        return Ok(ordering);
    }
    if let (Value::String(a), Value::String(b)) = (left, right) {
        return Ok(a.cmp(b));
    }
    schema(format!(
        "cannot order a {} against a {}",
        type_name(left),
        type_name(right)
    ))
}

pub fn eval(expr: &Expr, scope: &Scope) -> Result<Value, ExprError> {
    match expr {
        Expr::Literal(value) => Ok(value.clone()),
        Expr::List(items) => Ok(Value::Array(
            items
                .iter()
                .map(|item| eval(item, scope))
                .collect::<Result<_, _>>()?,
        )),
        Expr::Path { root, steps } => eval_path(root, steps, scope),
        Expr::Not(inner) => Ok(Value::Bool(!as_bool(
            &eval(inner, scope)?,
            "the operand of !",
        )?)),
        Expr::Binary { op, left, right } => {
            let left = eval(left, scope)?;
            let right = eval(right, scope)?;
            let result = match op {
                BinOp::And => {
                    as_bool(&left, "the left side of &&")?
                        & as_bool(&right, "the right side of &&")?
                }
                BinOp::Or => {
                    as_bool(&left, "the left side of ||")?
                        | as_bool(&right, "the right side of ||")?
                }
                BinOp::Eq => loose_eq(&left, &right),
                BinOp::Ne => !loose_eq(&left, &right),
                BinOp::Lt => order(&left, &right)?.is_lt(),
                BinOp::Le => order(&left, &right)?.is_le(),
                BinOp::Gt => order(&left, &right)?.is_gt(),
                BinOp::Ge => order(&left, &right)?.is_ge(),
                BinOp::In => match &right {
                    Value::Array(items) => items.iter().any(|item| loose_eq(&left, item)),
                    other => {
                        return schema(format!(
                            "the right side of `in` is a {}, not an array",
                            type_name(other)
                        ));
                    }
                },
            };
            Ok(Value::Bool(result))
        }
        Expr::Call { name, args } => eval_call(name, args, scope),
        Expr::Each {
            name,
            list,
            param,
            body,
        } => {
            let items = match eval(list, scope)? {
                Value::Array(items) => items,
                other => {
                    return schema(format!(
                        "{name}() needs an array, and its first argument is a {}",
                        type_name(&other)
                    ));
                }
            };
            let mut inner = scope.clone();
            let mut results = Vec::with_capacity(items.len());
            for item in items {
                inner.insert(param.clone(), item);
                results.push(eval(body, &inner)?);
            }
            if name == "map" {
                return Ok(Value::Array(results));
            }
            let mut hits = 0usize;
            for result in &results {
                if as_bool(result, &format!("the condition of {name}()"))? {
                    hits += 1;
                }
            }
            Ok(match name.as_str() {
                "any" => Value::Bool(hits > 0),
                "all" => Value::Bool(hits == results.len()),
                _ => Value::from(hits),
            })
        }
    }
}

fn eval_path(root: &str, steps: &[Step], scope: &Scope) -> Result<Value, ExprError> {
    let Some(mut current) = scope.get(root) else {
        let names: Vec<&str> = scope.keys().map(String::as_str).collect();
        return schema(format!(
            "'{root}' is not a known name. Known names: [{}]",
            names.join(", ")
        ));
    };
    for (depth, step) in steps.iter().enumerate() {
        let here = render_path(root, steps.get(..depth).unwrap_or_default());
        current = match (step, current) {
            (Step::Key(key), Value::Object(map)) => match map.get(key) {
                Some(next) => next,
                None => {
                    let keys: Vec<&str> = map.keys().map(String::as_str).collect();
                    return schema(format!(
                        "key '{key}' does not exist at '{here}'. Available keys: [{}]",
                        keys.join(", ")
                    ));
                }
            },
            (Step::Key(key), other) => {
                return schema(format!(
                    "cannot read key '{key}' at '{here}': it is a {}, not an object",
                    type_name(other)
                ));
            }
            (Step::Index(index), Value::Array(items)) => match items.get(*index) {
                Some(next) => next,
                None => {
                    return schema(format!(
                        "index {index} is out of range at '{here}': the array has {} element(s)",
                        items.len()
                    ));
                }
            },
            (Step::Index(index), other) => {
                return schema(format!(
                    "cannot read index {index} at '{here}': it is a {}, not an array",
                    type_name(other)
                ));
            }
        };
    }
    Ok(current.clone())
}

fn eval_call(name: &str, args: &[Expr], scope: &Scope) -> Result<Value, ExprError> {
    let values: Vec<Value> = args
        .iter()
        .map(|arg| eval(arg, scope))
        .collect::<Result<_, _>>()?;
    match (name, values.as_slice()) {
        ("len", [Value::Array(items)]) => Ok(Value::from(items.len())),
        ("len", [Value::Object(map)]) => Ok(Value::from(map.len())),
        ("len", [Value::String(text)]) => Ok(Value::from(text.chars().count())),
        ("len", [other]) => schema(format!("len() cannot measure a {}", type_name(other))),
        ("has", [Value::Object(map), Value::String(key)]) => Ok(Value::Bool(map.contains_key(key))),
        ("has", [other, _]) => schema(format!(
            "has() needs an object and a key name, and its first argument is a {}",
            type_name(other)
        )),
        ("matches", [Value::String(text), Value::String(pattern)]) => {
            let regex = regex::Regex::new(pattern)
                .map_err(|e| ExprError::Schema(format!("matches(): bad regex: {e}")))?;
            Ok(Value::Bool(regex.is_match(text)))
        }
        ("matches", [other, _]) => schema(format!(
            "matches() needs a string and a regex, and its first argument is a {}",
            type_name(other)
        )),
        _ => schema(format!("{name}() got the wrong arguments")),
    }
}

/// Evaluate a condition. A result that is not a bool is an error.
pub fn eval_bool(expr: &Expr, scope: &Scope, what: &str) -> Result<bool, ExprError> {
    as_bool(&eval(expr, scope)?, what)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scope(doc: Value) -> Scope {
        Scope::from([("$".to_string(), doc)])
    }

    fn run(source: &str, doc: Value) -> Result<Value, ExprError> {
        eval(&parse(source).unwrap(), &scope(doc))
    }

    fn run_list() -> Value {
        json!({
            "id": 4217,
            "state": "sent",
            "runs": [
                {"number": 11, "status": "SUCCESS", "job": {"name": "compile"}},
                {"number": 12, "status": "SUCCESS", "job": {"name": "package"}}
            ]
        })
    }

    #[test]
    fn a_missing_root_key_is_an_error_that_lists_the_keys() {
        let err = run("any($.entries, b => b.status == 'SUCCESS')", run_list()).unwrap_err();
        let ExprError::Schema(message) = err else {
            panic!("expected a schema error");
        };
        assert!(
            message.contains("key 'entries' does not exist at '$'"),
            "{message}"
        );
        assert!(message.contains("runs"), "{message}");
    }

    #[test]
    fn a_missing_item_key_is_an_error_even_when_the_other_operand_is_false() {
        let err = run(
            "any($.runs, b => b.status == 'NEVER' && b.title == 'package')",
            run_list(),
        )
        .unwrap_err();
        let ExprError::Schema(message) = err else {
            panic!("expected a schema error");
        };
        assert!(
            message.contains("key 'title' does not exist at 'b'"),
            "{message}"
        );
        assert!(message.contains("job"), "{message}");
    }

    #[test]
    fn an_empty_array_arms_and_the_real_predicate_matches() {
        let doc = json!({"runs": []});
        let source =
            "any($.runs, b => b.job.name == 'package' && b.status == 'SUCCESS')";
        assert_eq!(run(source, doc).unwrap(), json!(false));
        assert_eq!(run(source, run_list()).unwrap(), json!(true));
    }

    #[test]
    fn in_count_len_has_and_map() {
        let doc = run_list();
        assert_eq!(
            run("$.state in ['sent', 'done']", doc.clone()).unwrap(),
            json!(true)
        );
        assert_eq!(
            run(
                "count($.runs, b => b.status == 'SUCCESS') == len($.runs)",
                doc.clone()
            )
            .unwrap(),
            json!(true)
        );
        assert_eq!(
            run("has($, 'completion')", doc.clone()).unwrap(),
            json!(false)
        );
        assert_eq!(
            run(
                "map($.runs, b => [b.job.name, b.number])",
                doc.clone()
            )
            .unwrap(),
            json!([["compile", 11], ["package", 12]])
        );
        assert_eq!(
            run("$.id == 4217 && !($.state == 'failed')", doc).unwrap(),
            json!(true)
        );
    }

    #[test]
    fn a_wrong_type_is_an_error() {
        let doc = run_list();
        assert!(matches!(
            run("any($.state, s => s == 'x')", doc.clone()),
            Err(ExprError::Schema(_))
        ));
        assert!(matches!(
            run("$.state.name == 'x'", doc.clone()),
            Err(ExprError::Schema(_))
        ));
        assert!(matches!(
            run("$.id < 'x'", doc.clone()),
            Err(ExprError::Schema(_))
        ));
        assert!(matches!(
            run("$.state && true", doc),
            Err(ExprError::Schema(_))
        ));
    }

    #[test]
    fn syntax_errors_name_a_column() {
        assert!(matches!(parse("$.a =="), Err(ExprError::Syntax { .. })));
        assert!(matches!(parse("nope($.a)"), Err(ExprError::Syntax { .. })));
        assert!(matches!(parse("any($.a)"), Err(ExprError::Syntax { .. })));
        assert!(matches!(parse("$.a ) "), Err(ExprError::Syntax { .. })));
    }

    #[test]
    fn describe_shape_names_first_element_keys() {
        let shape = describe_shape(&json!([{"a": 1, "b": 2}]));
        assert_eq!(shape, "array(1) of object with keys [a, b]");
    }
}
