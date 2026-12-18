use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryMode {
    One,
    MaybeOne,
    Many,
    Exec,
}

impl QueryMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "one" => Some(Self::One),
            "maybeOne" => Some(Self::MaybeOne),
            "many" => Some(Self::Many),
            "exec" => Some(Self::Exec),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedParameter {
    pub name: String,
    /// 1-based placeholder index (`$1`, `$2`, ...).
    pub index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuery {
    pub name: String,
    pub mode: QueryMode,
    pub source_file: PathBuf,
    /// 1-based line of the `-- name:` header.
    pub line: usize,
    /// SQL as written, with `@param` names.
    pub sql: String,
    /// SQL with `@param` replaced by `$n` placeholders.
    pub normalized_sql: String,
    pub params: Vec<ParsedParameter>,
    /// Columns whose nullability the query forces with `AS "name?"` / `AS "name!"`.
    pub nullability: Vec<NullabilityOverride>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NullabilityOverride {
    /// Column name with the suffix removed.
    pub column: String,
    /// `true` for `?`, `false` for `!`.
    pub nullable: bool,
}

impl ParsedQuery {
    pub fn location(&self) -> String {
        format!("{}:{}", self.source_file.display(), self.line)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsType {
    pub ts_type: String,
    pub schema: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedField {
    pub name: String,
    pub nullable: bool,
    pub pg_type: String,
    pub ts_type: String,
    pub schema: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedParameter {
    pub name: String,
    pub index: usize,
    pub pg_type: String,
    pub ts_type: String,
    pub schema: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedQuery {
    pub name: String,
    pub mode: QueryMode,
    pub source_file: PathBuf,
    pub sql: String,
    /// The SQL the generated code runs: the normalized query, wrapped when
    /// some result columns need converting for the driver.
    pub runtime_sql: String,
    pub params: Vec<AnalyzedParameter>,
    pub fields: Vec<AnalyzedField>,
    /// Branded types the query's schemas refer to.
    pub brands: Vec<Brand>,
    /// Typed errors for the constraints the query can violate
    /// (empty unless `constraint_errors` is on).
    pub constraint_errors: Vec<ConstraintError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstraintError {
    /// The generated error class, for example `UsersEmailKeyViolation`.
    pub class_name: String,
    /// The table Postgres reports in the error.
    pub table: String,
    pub constraint: String,
    pub kind: crate::describe::ConstraintKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brand {
    pub name: String,
    /// The schema that gets branded, for example `Schema.String.check(Schema.isGUID())`.
    pub base_schema: String,
}
