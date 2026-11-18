//! Syntax for the Scheme subset used by Sandbox Profile Language sources.
//!
//! Parsing is deliberately separate from policy construction and application:
//! a source that is only partly understood must never turn into a permissive
//! policy. Evaluation decides which forms are supported; this layer preserves
//! their exact shape and source positions for that decision and its errors.

use std::fmt;

/// A byte range and its one-based starting source position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub column: usize,
}

/// One atomic SBPL value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Atom {
    Symbol(String),
    String(String),
    Regex(String),
    Integer(i64),
    Boolean(bool),
}

/// A parsed SBPL expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Expr {
    Atom { value: Atom, span: Span },
    List { values: Vec<Expr>, span: Span },
    Quote { value: Box<Expr>, span: Span },
}

impl Expr {
    pub(crate) fn span(&self) -> Span {
        match self {
            Self::Atom { span, .. } | Self::List { span, .. } | Self::Quote { span, .. } => *span,
        }
    }

    pub(crate) fn as_symbol(&self) -> Option<&str> {
        match self {
            Self::Atom {
                value: Atom::Symbol(value),
                ..
            } => Some(value),
            _ => None,
        }
    }
}

/// A syntax error with the position at which it became decidable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Error {
    pub message: String,
    pub span: Span,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} at line {}, column {}",
            self.message, self.span.line, self.span.column
        )
    }
}

impl std::error::Error for Error {}

struct Parser<'a> {
    source: &'a [u8],
    at: usize,
    line: usize,
    column: usize,
}

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source: source.as_bytes(),
            at: 0,
            line: 1,
            column: 1,
        }
    }

    fn position(&self) -> Span {
        Span {
            start: self.at,
            end: self.at,
            line: self.line,
            column: self.column,
        }
    }

    fn span_from(&self, start: Span) -> Span {
        Span {
            end: self.at,
            ..start
        }
    }

    fn error(&self, message: impl Into<String>) -> Error {
        Error {
            message: message.into(),
            span: self.position(),
        }
    }

    fn error_at(&self, start: Span, message: impl Into<String>) -> Error {
        Error {
            message: message.into(),
            span: self.span_from(start),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.source.get(self.at).copied()
    }

    fn peek_next(&self) -> Option<u8> {
        self.source.get(self.at + 1).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.at += 1;
        if byte == b'\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(byte)
    }

    fn skip_space_and_comments(&mut self) {
        loop {
            while self.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
                self.advance();
            }
            if self.peek() != Some(b';') {
                break;
            }
            while self.peek().is_some_and(|byte| byte != b'\n') {
                self.advance();
            }
        }
    }

    fn parse_all(mut self) -> Result<Vec<Expr>, Error> {
        let mut expressions = Vec::new();
        loop {
            self.skip_space_and_comments();
            if self.peek().is_none() {
                return Ok(expressions);
            }
            expressions.push(self.parse_expression()?);
        }
    }

    fn parse_expression(&mut self) -> Result<Expr, Error> {
        self.skip_space_and_comments();
        let start = self.position();
        match self.peek() {
            None => Err(self.error("expected an expression")),
            Some(b'(') => self.parse_list(start),
            Some(b')') => Err(self.error("unexpected ')'")),
            Some(b'\'') => {
                self.advance();
                self.skip_space_and_comments();
                if self.peek().is_none() {
                    return Err(self.error_at(start, "quote has no expression"));
                }
                let value = self.parse_expression()?;
                Ok(Expr::Quote {
                    value: Box::new(value),
                    span: self.span_from(start),
                })
            }
            Some(b'"') => self.parse_string(start, false),
            Some(b'#') if self.peek_next() == Some(b'"') => self.parse_string(start, true),
            Some(_) => self.parse_atom(start),
        }
    }

    fn parse_list(&mut self, start: Span) -> Result<Expr, Error> {
        self.advance();
        let mut values = Vec::new();
        loop {
            self.skip_space_and_comments();
            match self.peek() {
                Some(b')') => {
                    self.advance();
                    return Ok(Expr::List {
                        values,
                        span: self.span_from(start),
                    });
                }
                None => return Err(self.error_at(start, "expected ')'")),
                Some(_) => values.push(self.parse_expression()?),
            }
        }
    }

    fn parse_string(&mut self, start: Span, regex: bool) -> Result<Expr, Error> {
        if regex {
            self.advance();
        }
        self.advance();
        let mut value = Vec::new();
        loop {
            match self.advance() {
                Some(b'"') => {
                    let value = String::from_utf8(value)
                        .map_err(|_| self.error_at(start, "string is not valid UTF-8"))?;
                    let value = if regex {
                        Atom::Regex(value)
                    } else {
                        Atom::String(value)
                    };
                    return Ok(Expr::Atom {
                        value,
                        span: self.span_from(start),
                    });
                }
                Some(b'\\') => {
                    let Some(escaped) = self.advance() else {
                        return Err(self.error_at(start, "unterminated string escape"));
                    };
                    if regex {
                        if escaped == b'"' {
                            value.push(b'"');
                        } else if escaped == b'\\' {
                            value.push(b'\\');
                        } else {
                            value.push(b'\\');
                            value.push(escaped);
                        }
                    } else {
                        value.push(match escaped {
                            b'n' => b'\n',
                            b'r' => b'\r',
                            b't' => b'\t',
                            b'"' => b'"',
                            b'\\' => b'\\',
                            _ => {
                                return Err(self.error_at(
                                    start,
                                    format!("unsupported string escape \\{}", escaped as char),
                                ));
                            }
                        });
                    }
                }
                Some(byte) => value.push(byte),
                None => {
                    let kind = if regex { "regex" } else { "string" };
                    return Err(self.error_at(start, format!("unterminated {kind}")));
                }
            }
        }
    }

    fn parse_atom(&mut self, start: Span) -> Result<Expr, Error> {
        let begin = self.at;
        while self.peek().is_some_and(|byte| {
            !byte.is_ascii_whitespace() && !matches!(byte, b'(' | b')' | b'\'' | b';' | b'"')
        }) {
            self.advance();
        }
        if self.at == begin {
            return Err(self.error("expected an atom"));
        }
        let text = std::str::from_utf8(&self.source[begin..self.at])
            .map_err(|_| self.error_at(start, "atom is not valid UTF-8"))?;
        let value = match text {
            "#t" => Atom::Boolean(true),
            "#f" => Atom::Boolean(false),
            _ => text
                .parse::<i64>()
                .map_or_else(|_| Atom::Symbol(text.to_owned()), Atom::Integer),
        };
        Ok(Expr::Atom {
            value,
            span: self.span_from(start),
        })
    }
}

/// Parse all top-level forms in one SBPL source string.
pub(crate) fn parse(source: &str) -> Result<Vec<Expr>, Error> {
    Parser::new(source).parse_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(expression: &Expr) -> &[Expr] {
        let Expr::List { values, .. } = expression else {
            panic!("expected a list: {expression:?}");
        };
        values
    }

    #[test]
    fn parses_profile_forms_comments_quotes_and_regexes() {
        let source = r#"
            ; one comment before the version
            (version 1)
            (define (enabled? name) (string=? (param name) "TRUE"))
            (if (not (defined? 'path)) (define path literal))
            (deny default (with no-log))
            (allow file-read-data
                (path "/tmp/a")
                (regex #"^/Library/.*/\.plist$"))
        "#;
        let parsed = parse(source).unwrap();
        assert_eq!(parsed.len(), 5);
        assert_eq!(list(&parsed[0])[0].as_symbol(), Some("version"));
        assert_eq!(list(&parsed[1])[0].as_symbol(), Some("define"));
        let condition = list(&parsed[2]);
        assert_eq!(condition[0].as_symbol(), Some("if"));
        let quoted = &list(&list(&condition[1])[1])[1];
        assert!(matches!(quoted, Expr::Quote { .. }));
        let allow = list(&parsed[4]);
        let regex = &list(&allow[3])[1];
        assert!(matches!(
            regex,
            Expr::Atom {
                value: Atom::Regex(value),
                ..
            } if value == "^/Library/.*/\\.plist$"
        ));
    }

    #[test]
    fn preserves_named_let_and_recursive_call_structure() {
        let parsed = parse(
            "(let ((count (string->number (param \"COUNT\"))))\n\
             (let loop ((i 0)) (if (< i count) (loop (+ i 1)))))",
        )
        .unwrap();
        let outer = list(&parsed[0]);
        assert_eq!(outer[0].as_symbol(), Some("let"));
        let named = list(&outer[2]);
        assert_eq!(named[0].as_symbol(), Some("let"));
        assert_eq!(named[1].as_symbol(), Some("loop"));
        let bindings = list(&named[2]);
        assert_eq!(list(&bindings[0])[0].as_symbol(), Some("i"));
    }

    #[test]
    fn parses_signed_integers_and_booleans_without_retyping_symbols() {
        let parsed = parse("(-17 0 +12 #t #f tcp)").unwrap();
        assert_eq!(
            list(&parsed[0])
                .iter()
                .map(|expression| match expression {
                    Expr::Atom { value, .. } => value.clone(),
                    _ => panic!("unexpected list"),
                })
                .collect::<Vec<_>>(),
            [
                Atom::Integer(-17),
                Atom::Integer(0),
                Atom::Integer(12),
                Atom::Boolean(true),
                Atom::Boolean(false),
                Atom::Symbol("tcp".to_owned()),
            ]
        );
    }

    #[test]
    fn reports_the_opening_position_of_an_unterminated_list() {
        let error = parse("(version 1)\n  (allow file-read*").unwrap_err();
        assert_eq!(error.message, "expected ')'");
        assert_eq!((error.span.line, error.span.column), (2, 3));
    }

    #[test]
    fn rejects_unknown_string_escapes_and_unterminated_regexes() {
        let error = parse(r#"(path "bad\q")"#).unwrap_err();
        assert_eq!(error.message, "unsupported string escape \\q");
        assert_eq!((error.span.line, error.span.column), (1, 7));

        let error = parse(r#"(regex #"unterminated)"#).unwrap_err();
        assert_eq!(error.message, "unterminated regex");
        assert_eq!((error.span.line, error.span.column), (1, 8));
    }

    #[test]
    fn rejects_unmatched_closing_parentheses_and_empty_quotes() {
        let error = parse(")").unwrap_err();
        assert_eq!(error.message, "unexpected ')'");
        assert_eq!((error.span.line, error.span.column), (1, 1));

        let error = parse("'").unwrap_err();
        assert_eq!(error.message, "quote has no expression");
    }
}
