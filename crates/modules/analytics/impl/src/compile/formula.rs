//! The formula of an ad hoc trend (plan DT4 D12): `+ - * /`, parentheses, unary minus, decimal
//! numbers and series ids. It is parsed here and evaluated in Rust for each point; nothing of a
//! formula ever reaches SQL. A null operand or a division by zero gives null.

use wrapt_core::FieldError;

use super::CompileResult;

const MAX_LEN: usize = 500;
const MAX_DEPTH: usize = 32;
const POINTER: &str = "/formula";

#[derive(Debug, Clone, PartialEq)]
enum Expr {
    Num(f64),
    Id(String),
    Neg(Box<Expr>),
    Bin(Box<Expr>, char, Box<Expr>),
}

/// A parsed formula.
#[derive(Debug, Clone, PartialEq)]
pub struct Formula {
    expr: Expr,
}

fn fail(code: &str, message: String) -> FieldError {
    FieldError::new(POINTER, code, message)
}

struct Parser<'a> {
    chars: Vec<char>,
    pos: usize,
    known: &'a [&'a str],
    depth: usize,
}

impl Parser<'_> {
    fn skip(&mut self) {
        while self.chars.get(self.pos).is_some_and(|c| c.is_whitespace()) {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.skip();
        self.chars.get(self.pos).copied()
    }

    fn expr(&mut self) -> CompileResult<Expr> {
        let mut left = self.term()?;
        while let Some(op @ ('+' | '-')) = self.peek() {
            self.pos += 1;
            let right = self.term()?;
            left = Expr::Bin(Box::new(left), op, Box::new(right));
        }
        Ok(left)
    }

    fn term(&mut self) -> CompileResult<Expr> {
        let mut left = self.unary()?;
        while let Some(op @ ('*' | '/')) = self.peek() {
            self.pos += 1;
            let right = self.unary()?;
            left = Expr::Bin(Box::new(left), op, Box::new(right));
        }
        Ok(left)
    }

    fn unary(&mut self) -> CompileResult<Expr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(fail(
                "invalid_formula",
                "the formula is nested too deeply".to_owned(),
            ));
        }
        let out = if self.peek() == Some('-') {
            self.pos += 1;
            self.unary().map(|e| Expr::Neg(Box::new(e)))
        } else {
            self.primary()
        };
        self.depth -= 1;
        out
    }

    fn primary(&mut self) -> CompileResult<Expr> {
        let Some(c) = self.peek() else {
            return Err(fail(
                "invalid_formula",
                "the formula ends where a number, a series or `(` was expected".to_owned(),
            ));
        };
        if c == '(' {
            self.pos += 1;
            let inner = self.expr()?;
            if self.peek() == Some(')') {
                self.pos += 1;
                return Ok(inner);
            }
            return Err(self.unexpected("`)`"));
        }
        if c.is_ascii_digit() {
            return self.number();
        }
        if c.is_ascii_uppercase() {
            let start = self.pos;
            while self
                .chars
                .get(self.pos)
                .is_some_and(char::is_ascii_alphanumeric)
            {
                self.pos += 1;
            }
            let id: String = self.chars[start..self.pos].iter().collect();
            if id.len() != 1 {
                return Err(fail(
                    "invalid_formula",
                    format!("`{id}` is not a series id (A to F)"),
                ));
            }
            if !self.known.contains(&id.as_str()) {
                return Err(fail(
                    "unknown_series",
                    format!("the formula uses the series `{id}`, which the query does not define"),
                ));
            }
            return Ok(Expr::Id(id));
        }
        Err(self.unexpected("a number, a series id or `(`"))
    }

    fn number(&mut self) -> CompileResult<Expr> {
        let start = self.pos;
        while self.chars.get(self.pos).is_some_and(char::is_ascii_digit) {
            self.pos += 1;
        }
        if self.chars.get(self.pos) == Some(&'.') {
            self.pos += 1;
            let fraction = self.pos;
            while self.chars.get(self.pos).is_some_and(char::is_ascii_digit) {
                self.pos += 1;
            }
            if self.pos == fraction {
                return Err(self.unexpected("a digit after `.`"));
            }
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        let value: f64 = text
            .parse()
            .map_err(|_| fail("invalid_formula", format!("`{text}` is not a number")))?;
        if !value.is_finite() {
            return Err(fail("invalid_formula", format!("`{text}` is too large")));
        }
        Ok(Expr::Num(value))
    }

    fn unexpected(&mut self, wanted: &str) -> FieldError {
        let found = self
            .peek()
            .map_or_else(|| "the end of the formula".to_owned(), |c| format!("`{c}`"));
        fail(
            "invalid_formula",
            format!(
                "expected {wanted} at position {}, found {found}",
                self.pos + 1
            ),
        )
    }
}

impl Formula {
    /// Parses `text`; `known` lists the series ids the query defines.
    ///
    /// # Errors
    /// `invalid_formula` for a syntax error, `unknown_series` for an id the query does not
    /// define, both at `/formula`.
    pub fn parse(text: &str, known: &[&str]) -> CompileResult<Self> {
        if text.len() > MAX_LEN {
            return Err(fail(
                "invalid_formula",
                format!("a formula is at most {MAX_LEN} characters"),
            ));
        }
        let mut parser = Parser {
            chars: text.chars().collect(),
            pos: 0,
            known,
            depth: 0,
        };
        let expr = parser.expr()?;
        if parser.peek().is_some() {
            return Err(parser.unexpected("an operator or the end of the formula"));
        }
        Ok(Self { expr })
    }

    /// The series ids the formula reads, sorted and distinct.
    #[must_use]
    pub fn ids(&self) -> Vec<String> {
        fn walk(e: &Expr, out: &mut Vec<String>) {
            match e {
                Expr::Num(_) => {}
                Expr::Id(id) => out.push(id.clone()),
                Expr::Neg(inner) => walk(inner, out),
                Expr::Bin(l, _, r) => {
                    walk(l, out);
                    walk(r, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.expr, &mut out);
        out.sort();
        out.dedup();
        out
    }

    /// The value for one point; `value` gives the point of each series id (`None` for null).
    /// Null in, null out; a division by zero is null.
    pub fn eval(&self, value: impl Fn(&str) -> Option<f64>) -> Option<f64> {
        fn go(e: &Expr, value: &dyn Fn(&str) -> Option<f64>) -> Option<f64> {
            match e {
                Expr::Num(n) => Some(*n),
                Expr::Id(id) => value(id),
                Expr::Neg(inner) => go(inner, value).map(|v| -v),
                Expr::Bin(l, op, r) => {
                    let (a, b) = (go(l, value)?, go(r, value)?);
                    let out = match op {
                        '+' => a + b,
                        '-' => a - b,
                        '*' => a * b,
                        _ => {
                            if b == 0.0 {
                                return None;
                            }
                            a / b
                        }
                    };
                    out.is_finite().then_some(out)
                }
            }
        }
        go(&self.expr, &value)
    }
}
