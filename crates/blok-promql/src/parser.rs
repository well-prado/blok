//! Parser of the PromQL subset (see the crate README): anything valid outside it is
//! [`Error::Unsupported`], anything invalid is [`Error::Parse`].

use crate::Error;
use crate::ast::{AggOp, BinOp, Expr, Func, Grouping, Selector, ValueType, VectorMatching};
use crate::lexer::{Tok, lex};
use crate::model::{METRIC_NAME, MatchOp, Matcher};

/// Aggregations PromQL has and this crate does not evaluate.
const UNSUPPORTED_AGGREGATIONS: [&str; 9] = [
    "stddev",
    "stdvar",
    "topk",
    "bottomk",
    "quantile",
    "count_values",
    "group",
    "limitk",
    "limit_ratio",
];

/// Parses a query of the subset.
pub fn parse(query: &str) -> Result<Expr, Error> {
    let mut p = Parser {
        toks: lex(query)?,
        pos: 0,
        next_id: 0,
    };
    let expr = p.expr(0)?;
    match p.peek() {
        Tok::Eof => Ok(expr),
        t => Err(Error::Parse(format!(
            "unexpected {t:?} after the expression"
        ))),
    }
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    next_id: usize,
}

fn unsupported(what: impl std::fmt::Display) -> Error {
    Error::Unsupported(format!("{what} is not supported by BLOK's PromQL subset"))
}

impl Parser {
    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::Eof)
    }

    fn bump(&mut self) -> Tok {
        let t = self.peek().clone();
        self.pos += 1;
        t
    }

    fn expect(&mut self, want: &Tok, what: &str) -> Result<(), Error> {
        let got = self.bump();
        if &got == want {
            Ok(())
        } else {
            Err(Error::Parse(format!("expected {what}, found {got:?}")))
        }
    }

    fn is_keyword(&self, word: &str) -> bool {
        matches!(self.peek(), Tok::Ident(w) if w.eq_ignore_ascii_case(word))
    }

    /// The binary operator at the cursor, if any.
    fn binary_op(&self) -> Result<Option<BinOp>, Error> {
        Ok(Some(match self.peek() {
            Tok::Add => BinOp::Add,
            Tok::Sub => BinOp::Sub,
            Tok::Mul => BinOp::Mul,
            Tok::Div => BinOp::Div,
            Tok::Mod => BinOp::Mod,
            Tok::EqEq => BinOp::Eq,
            Tok::Neq => BinOp::Ne,
            Tok::Lt => BinOp::Lt,
            Tok::Le => BinOp::Le,
            Tok::Gt => BinOp::Gt,
            Tok::Ge => BinOp::Ge,
            Tok::Pow => return Err(unsupported("the `^` operator")),
            Tok::Ident(w) => match w.to_ascii_lowercase().as_str() {
                "and" => BinOp::And,
                "or" => BinOp::Or,
                "unless" => BinOp::Unless,
                "atan2" => return Err(unsupported("the `atan2` operator")),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        }))
    }

    fn expr(&mut self, min_prec: u8) -> Result<Expr, Error> {
        let mut lhs = self.unary()?;
        while let Some(op) = self.binary_op()? {
            if op.precedence() < min_prec {
                break;
            }
            self.bump();
            let return_bool = if self.is_keyword("bool") {
                self.bump();
                true
            } else {
                false
            };
            let matching = self.matching()?;
            let rhs = self.expr(op.precedence() + 1)?;
            lhs = binary(op, lhs, rhs, return_bool, matching)?;
        }
        Ok(lhs)
    }

    fn matching(&mut self) -> Result<Option<VectorMatching>, Error> {
        let on = if self.is_keyword("on") {
            true
        } else if self.is_keyword("ignoring") {
            false
        } else {
            return Ok(None);
        };
        self.bump();
        let labels = self.label_list()?;
        if self.is_keyword("group_left") || self.is_keyword("group_right") {
            return Err(unsupported("many-to-one matching (group_left/group_right)"));
        }
        Ok(Some(VectorMatching { on, labels }))
    }

    fn unary(&mut self) -> Result<Expr, Error> {
        match self.peek() {
            Tok::Sub => {
                self.bump();
                let e = self.unary()?;
                if e.value_type() == ValueType::Matrix {
                    return Err(Error::Parse("unary expression only allowed on expressions of type scalar or instant vector".into()));
                }
                Ok(match e {
                    Expr::Number(n) => Expr::Number(-n),
                    e => Expr::Neg(Box::new(e)),
                })
            }
            Tok::Add => {
                self.bump();
                self.unary()
            }
            Tok::LParen => {
                let e = self.primary()?;
                self.paren_postfix(e)
            }
            _ => {
                let e = self.primary()?;
                self.postfix(e)
            }
        }
    }

    /// After `( expr )` only a subquery (unsupported) or `@` (unsupported) may follow; a range or
    /// an offset there is invalid, as in Prometheus.
    fn paren_postfix(&mut self, e: Expr) -> Result<Expr, Error> {
        match self.peek() {
            Tok::LBracket => {
                let subquery = matches!(self.toks.get(self.pos + 2), Some(Tok::Colon));
                if subquery {
                    Err(unsupported("a subquery"))
                } else {
                    Err(Error::Parse("ranges only allowed for vector selectors".into()))
                }
            }
            Tok::At => Err(unsupported("the `@` modifier")),
            _ if self.is_keyword("offset") => Err(Error::Parse(
                "offset modifier must be preceded by an instant vector selector or range vector selector".into(),
            )),
            _ => Ok(e),
        }
    }

    fn postfix(&mut self, e: Expr) -> Result<Expr, Error> {
        let mut e = e;
        if matches!(self.peek(), Tok::LBracket) {
            let Expr::Selector(selector) = e else {
                return Err(unsupported("a subquery"));
            };
            if selector.offset_ms != 0 {
                return Err(Error::Parse(
                    "offset must follow the range: `v[5m] offset 1m`".into(),
                ));
            }
            self.bump();
            let Tok::Duration(range_ms) = self.bump() else {
                return Err(Error::Parse(
                    "expected a duration in the range selector".into(),
                ));
            };
            if matches!(self.peek(), Tok::Colon) {
                return Err(unsupported("a subquery"));
            }
            self.expect(&Tok::RBracket, "`]`")?;
            if range_ms <= 0 {
                return Err(Error::Parse("range must be positive".into()));
            }
            e = Expr::Range { selector, range_ms };
        }
        if self.is_keyword("offset") {
            self.bump();
            let negative = matches!(self.peek(), Tok::Sub) && {
                self.bump();
                true
            };
            let Tok::Duration(d) = self.bump() else {
                return Err(Error::Parse("expected a duration after offset".into()));
            };
            let d = if negative { -d } else { d };
            match &mut e {
                Expr::Selector(s) | Expr::Range { selector: s, .. } if s.offset_ms == 0 => {
                    s.offset_ms = d;
                }
                Expr::Selector(_) | Expr::Range { .. } => {
                    return Err(Error::Parse("offset may not be set multiple times".into()));
                }
                _ => {
                    return Err(Error::Parse(
                        "offset modifier must be preceded by a vector or range selector".into(),
                    ));
                }
            }
        }
        if matches!(self.peek(), Tok::At) {
            return Err(unsupported("the `@` modifier"));
        }
        Ok(e)
    }

    fn primary(&mut self) -> Result<Expr, Error> {
        match self.bump() {
            Tok::Number(n) => Ok(Expr::Number(n)),
            Tok::Str(_) => Err(unsupported("a string literal")),
            Tok::LParen => {
                let e = self.expr(0)?;
                self.expect(&Tok::RParen, "`)`")?;
                Ok(e)
            }
            Tok::LBrace => self.selector(None),
            Tok::Ident(word) => self.identifier(word),
            t => Err(Error::Parse(format!("unexpected {t:?}"))),
        }
    }

    fn identifier(&mut self, word: String) -> Result<Expr, Error> {
        if let Some(op) = agg_op(&word) {
            return self.aggregation(op);
        }
        if UNSUPPORTED_AGGREGATIONS.contains(&word.as_str()) {
            return Err(unsupported(format!("the `{word}` aggregation")));
        }
        if matches!(self.peek(), Tok::LParen) {
            let func = Func::from_name(&word)
                .ok_or_else(|| unsupported(format!("the function `{word}`")))?;
            return self.call(func);
        }
        if matches!(self.peek(), Tok::LBrace) {
            self.bump();
        } else {
            return self.finish_selector(Some(word), Vec::new());
        }
        self.selector(Some(word))
    }

    /// The matchers after `{` (already consumed).
    fn selector(&mut self, name: Option<String>) -> Result<Expr, Error> {
        let mut matchers = Vec::new();
        while !matches!(self.peek(), Tok::RBrace) {
            let label = match self.bump() {
                Tok::Ident(l) if !l.contains(':') => l,
                Tok::Str(_) => return Err(unsupported("a quoted metric or label name")),
                t => return Err(Error::Parse(format!("expected a label name, found {t:?}"))),
            };
            let op = match self.bump() {
                Tok::Assign => MatchOp::Eq,
                Tok::Neq => MatchOp::Neq,
                Tok::ReMatch => MatchOp::Re,
                Tok::ReNoMatch => MatchOp::Nre,
                t => {
                    return Err(Error::Parse(format!(
                        "expected a label matching operator, found {t:?}"
                    )));
                }
            };
            let Tok::Str(value) = self.bump() else {
                return Err(Error::Parse("expected a quoted label value".into()));
            };
            matchers.push(Matcher::new(label, op, value)?);
            match self.peek() {
                Tok::Comma => {
                    self.bump();
                }
                Tok::RBrace => {}
                t => return Err(Error::Parse(format!("expected `,` or `}}`, found {t:?}"))),
            }
        }
        self.bump();
        self.finish_selector(name, matchers)
    }

    fn finish_selector(
        &mut self,
        name: Option<String>,
        mut matchers: Vec<Matcher>,
    ) -> Result<Expr, Error> {
        if let Some(n) = &name {
            if matchers.iter().any(|m| m.name() == METRIC_NAME) {
                return Err(Error::Parse(format!(
                    "metric name must not be set twice: {n:?}"
                )));
            }
            matchers.insert(0, Matcher::equal(METRIC_NAME, n.clone()));
        }
        if matchers.iter().all(|m| m.matches("")) {
            return Err(Error::Parse(
                "vector selector must contain at least one non-empty matcher".into(),
            ));
        }
        let id = self.next_id;
        self.next_id += 1;
        Ok(Expr::Selector(Selector {
            id,
            name,
            matchers,
            offset_ms: 0,
        }))
    }

    fn label_list(&mut self) -> Result<Vec<String>, Error> {
        self.expect(&Tok::LParen, "`(`")?;
        let mut labels = Vec::new();
        while !matches!(self.peek(), Tok::RParen) {
            match self.bump() {
                Tok::Ident(l) if !l.contains(':') => labels.push(l),
                t => return Err(Error::Parse(format!("expected a label name, found {t:?}"))),
            }
            match self.peek() {
                Tok::Comma => {
                    self.bump();
                }
                Tok::RParen => {}
                t => return Err(Error::Parse(format!("expected `,` or `)`, found {t:?}"))),
            }
        }
        self.bump();
        Ok(labels)
    }

    fn grouping(&mut self) -> Result<Option<Grouping>, Error> {
        if self.is_keyword("by") {
            self.bump();
            Ok(Some(Grouping::By(self.label_list()?)))
        } else if self.is_keyword("without") {
            self.bump();
            Ok(Some(Grouping::Without(self.label_list()?)))
        } else {
            Ok(None)
        }
    }

    fn aggregation(&mut self, op: AggOp) -> Result<Expr, Error> {
        let before = self.grouping()?;
        let args = self.args()?;
        let after = self.grouping()?;
        let grouping = match (before, after) {
            (Some(_), Some(_)) => {
                return Err(Error::Parse("aggregation has two grouping clauses".into()));
            }
            (g, None) | (None, g) => g.unwrap_or(Grouping::By(Vec::new())),
        };
        let [expr]: [Expr; 1] = args.try_into().map_err(|_| {
            Error::Parse("wrong number of arguments for the aggregation, expected 1".into())
        })?;
        if expr.value_type() != ValueType::Vector {
            return Err(Error::Parse(
                "expected type instant vector in aggregation expression".into(),
            ));
        }
        Ok(Expr::Aggregate {
            op,
            grouping,
            expr: Box::new(expr),
        })
    }

    fn args(&mut self) -> Result<Vec<Expr>, Error> {
        self.expect(&Tok::LParen, "`(`")?;
        let mut args = Vec::new();
        while !matches!(self.peek(), Tok::RParen) {
            args.push(self.expr(0)?);
            match self.peek() {
                Tok::Comma => {
                    self.bump();
                }
                Tok::RParen => {}
                t => return Err(Error::Parse(format!("expected `,` or `)`, found {t:?}"))),
            }
        }
        self.bump();
        Ok(args)
    }

    fn call(&mut self, func: Func) -> Result<Expr, Error> {
        let args = self.args()?;
        let want = func.arg_types();
        if args.len() != want.len() {
            return Err(Error::Parse(format!(
                "expected {} argument(s) in call to {func:?}, got {}",
                want.len(),
                args.len()
            )));
        }
        for (arg, ty) in args.iter().zip(want) {
            if arg.value_type() != *ty {
                return Err(Error::Parse(format!(
                    "expected type {ty:?} in call to {func:?}, got {:?}",
                    arg.value_type()
                )));
            }
        }
        Ok(Expr::Call { func, args })
    }
}

fn agg_op(word: &str) -> Option<AggOp> {
    Some(match word {
        "sum" => AggOp::Sum,
        "avg" => AggOp::Avg,
        "max" => AggOp::Max,
        "min" => AggOp::Min,
        "count" => AggOp::Count,
        _ => return None,
    })
}

fn binary(
    op: BinOp,
    lhs: Expr,
    rhs: Expr,
    return_bool: bool,
    matching: Option<VectorMatching>,
) -> Result<Expr, Error> {
    let (lt, rt) = (lhs.value_type(), rhs.value_type());
    if lt == ValueType::Matrix || rt == ValueType::Matrix {
        return Err(Error::Parse(
            "binary expression must contain only scalar and instant vector types".into(),
        ));
    }
    if return_bool && !op.is_comparison() {
        return Err(Error::Parse(
            "bool modifier can only be used on comparison operators".into(),
        ));
    }
    let both_scalar = lt == ValueType::Scalar && rt == ValueType::Scalar;
    if both_scalar && op.is_comparison() && !return_bool {
        return Err(Error::Parse(
            "comparisons between scalars must use BOOL modifier".into(),
        ));
    }
    let vector_pair = lt == ValueType::Vector && rt == ValueType::Vector;
    if op.is_set() && !vector_pair {
        return Err(Error::Parse(
            "set operators (and, or, unless) are only allowed between instant vectors".into(),
        ));
    }
    if matching.is_some() && !vector_pair {
        return Err(Error::Parse(
            "vector matching only allowed between instant vectors".into(),
        ));
    }
    let matching = matching.unwrap_or_default();
    Ok(Expr::Binary {
        op,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
        return_bool,
        matching,
    })
}
