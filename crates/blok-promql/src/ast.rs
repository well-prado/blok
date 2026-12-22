//! The parsed query.

use crate::model::Matcher;

/// The type an expression evaluates to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    /// A number.
    Scalar,
    /// One sample per series at the evaluation time.
    Vector,
    /// The samples of each series over a range (only a range selector).
    Matrix,
}

/// A vector selector: `name{matchers} offset d`.
#[derive(Debug, Clone, PartialEq)]
pub struct Selector {
    /// Index of the selector in the query, used to fetch its data once.
    pub id: usize,
    /// The metric name if written outside the braces.
    pub name: Option<String>,
    /// Every matcher, `__name__` included.
    pub matchers: Vec<Matcher>,
    /// `offset`, in milliseconds (may be negative).
    pub offset_ms: i64,
}

/// Binary operators of the subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Mod,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `and`
    And,
    /// `or`
    Or,
    /// `unless`
    Unless,
}

impl BinOp {
    /// Whether it is a comparison (a filter unless `bool`).
    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            Self::Eq | Self::Ne | Self::Lt | Self::Le | Self::Gt | Self::Ge
        )
    }

    /// Whether it is a set operator (`and`, `or`, `unless`), which matches many to many.
    pub fn is_set(self) -> bool {
        matches!(self, Self::And | Self::Or | Self::Unless)
    }

    pub(crate) fn precedence(self) -> u8 {
        match self {
            Self::Or => 1,
            Self::And | Self::Unless => 2,
            Self::Eq | Self::Ne | Self::Lt | Self::Le | Self::Gt | Self::Ge => 3,
            Self::Add | Self::Sub => 4,
            Self::Mul | Self::Div | Self::Mod => 5,
        }
    }
}

/// Aggregation operators of the subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggOp {
    /// `sum`
    Sum,
    /// `avg`
    Avg,
    /// `max`
    Max,
    /// `min`
    Min,
    /// `count`
    Count,
}

/// `by (...)` or `without (...)`; no clause is `By(vec![])`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Grouping {
    /// Keep only these labels.
    By(Vec<String>),
    /// Drop these labels and `__name__`.
    Without(Vec<String>),
}

/// `on (...)` / `ignoring (...)` of a one-to-one vector match or a set operator.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VectorMatching {
    /// `true` for `on`, `false` for `ignoring` (or no clause).
    pub on: bool,
    /// The labels listed.
    pub labels: Vec<String>,
}

/// Functions of the subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Func {
    /// `rate(v[d])`
    Rate,
    /// `irate(v[d])`
    Irate,
    /// `increase(v[d])`
    Increase,
    /// `delta(v[d])`
    Delta,
    /// `idelta(v[d])`
    Idelta,
    /// `histogram_quantile(q, v)`
    HistogramQuantile,
}

impl Func {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "rate" => Self::Rate,
            "irate" => Self::Irate,
            "increase" => Self::Increase,
            "delta" => Self::Delta,
            "idelta" => Self::Idelta,
            "histogram_quantile" => Self::HistogramQuantile,
            _ => return None,
        })
    }

    pub(crate) fn arg_types(self) -> &'static [ValueType] {
        match self {
            Self::HistogramQuantile => &[ValueType::Scalar, ValueType::Vector],
            _ => &[ValueType::Matrix],
        }
    }
}

/// A parsed expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// A number literal.
    Number(f64),
    /// An instant vector selector.
    Selector(Selector),
    /// A range selector `sel[range]`.
    Range {
        /// The selector (its offset included).
        selector: Selector,
        /// The range in milliseconds.
        range_ms: i64,
    },
    /// Unary minus.
    Neg(Box<Expr>),
    /// A binary operation.
    Binary {
        /// The operator.
        op: BinOp,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
        /// The `bool` modifier of a comparison.
        return_bool: bool,
        /// Vector matching between two vectors.
        matching: VectorMatching,
    },
    /// An aggregation.
    Aggregate {
        /// The operator.
        op: AggOp,
        /// `by` / `without`.
        grouping: Grouping,
        /// The aggregated vector.
        expr: Box<Expr>,
    },
    /// A function call.
    Call {
        /// The function.
        func: Func,
        /// Its arguments.
        args: Vec<Expr>,
    },
}

impl Expr {
    /// The type the expression evaluates to.
    pub fn value_type(&self) -> ValueType {
        match self {
            Self::Number(_) => ValueType::Scalar,
            Self::Range { .. } => ValueType::Matrix,
            Self::Neg(e) => e.value_type(),
            Self::Binary { lhs, rhs, .. } => {
                if lhs.value_type() == ValueType::Scalar && rhs.value_type() == ValueType::Scalar {
                    ValueType::Scalar
                } else {
                    ValueType::Vector
                }
            }
            Self::Selector(_) | Self::Aggregate { .. } | Self::Call { .. } => ValueType::Vector,
        }
    }
}
