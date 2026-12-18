//! What the Postgres parse tree says about a query, beyond what Describe reports.
//!
//! RowDescription tells us which table column each result column came from,
//! but not whether that table sits on the nullable side of an outer join, and
//! nothing about expressions. This module parses the statement with the real
//! Postgres parser (pg_query) and records, for each target-list entry, where
//! its value comes from.

use pg_query::protobuf::node::Node as N;
use pg_query::protobuf::{self, AExprKind, JoinType, SetOperation, SubLinkType};

/// A table, subquery or function in a FROM clause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeEntry {
    /// The name columns are qualified with: the alias, else the relation name.
    pub name: String,
    /// The relation, when the entry is a table or view (not a CTE or subquery).
    pub relation: Option<Relation>,
    /// On the nullable side of a LEFT, RIGHT or FULL join.
    pub nullable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Relation {
    pub schema: Option<String>,
    pub name: String,
}

impl Relation {
    /// `schema.name` with identifiers quoted, for `to_regclass`.
    pub fn qualified(&self) -> String {
        match &self.schema {
            Some(schema) => format!("{}.{}", quote_ident(schema), quote_ident(&self.name)),
            None => quote_ident(&self.name),
        }
    }
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Where one target-list entry gets its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `*` or `alias.*`: every column of these range entries, in order.
    Star(Vec<usize>),
    /// A column reference. `entry` is the range entry when it can be told
    /// from the qualifier (or there is only one entry).
    Column {
        entry: Option<usize>,
        column: String,
    },
    /// Any other expression; `non_null` when it can never be NULL.
    Expr { non_null: bool },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatementInfo {
    pub range: Vec<RangeEntry>,
    /// Result columns in order, when the statement's output can be traced
    /// (a plain SELECT or a RETURNING list). `None` for set operations and
    /// statements we do not understand.
    pub targets: Option<Vec<Target>>,
    /// Parameters compared with, assigned to or inserted into a column.
    pub params: Vec<ParamUse>,
    /// The table an INSERT, UPDATE or DELETE writes to.
    pub write: Option<Write>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    Insert,
    Update,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    pub kind: WriteKind,
    pub relation: Relation,
}

/// `$n` used directly against a column: `col = $n`, `col = ANY($n)`,
/// `col IN ($n, ...)`, `SET col = $n` or `INSERT (col) VALUES ($n)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamUse {
    /// 1-based parameter number.
    pub number: usize,
    pub entry: Option<usize>,
    pub column: String,
    /// Through `= ANY($n)`: the parameter is an array of the column's values.
    pub any: bool,
}

/// Parses one statement. Returns `None` when pg_query cannot parse it (the
/// server reports syntax errors with better positions anyway).
pub fn analyze(sql: &str) -> Option<StatementInfo> {
    let parsed = pg_query::parse(sql, 0).ok()?;
    let stmt = parsed
        .protobuf
        .stmts
        .first()?
        .stmt
        .as_ref()?
        .node
        .as_ref()?;
    let mut builder = Builder::default();
    let info = match stmt {
        N::SelectStmt(select) => builder.select(select),
        N::InsertStmt(insert) => {
            builder.collect_ctes(insert.with_clause.as_ref());
            if let Some(relation) = &insert.relation {
                builder.range_var(relation, false);
                builder.set_write(WriteKind::Insert, relation);
            }
            builder.insert_params(insert);
            builder.returning(insert.returning_clause.as_ref())
        }
        N::UpdateStmt(update) => {
            builder.collect_ctes(update.with_clause.as_ref());
            if let Some(relation) = &update.relation {
                builder.range_var(relation, false);
                builder.set_write(WriteKind::Update, relation);
            }
            for item in &update.from_clause {
                builder.add_from_item(item, false);
            }
            builder.assignments(&update.target_list);
            if let Some(clause) = &update.where_clause {
                builder.collect_params(clause);
            }
            builder.returning(update.returning_clause.as_ref())
        }
        N::DeleteStmt(delete) => {
            builder.collect_ctes(delete.with_clause.as_ref());
            if let Some(relation) = &delete.relation {
                builder.range_var(relation, false);
                builder.set_write(WriteKind::Delete, relation);
            }
            for item in &delete.using_clause {
                builder.add_from_item(item, false);
            }
            if let Some(clause) = &delete.where_clause {
                builder.collect_params(clause);
            }
            builder.returning(delete.returning_clause.as_ref())
        }
        _ => StatementInfo::default(),
    };
    Some(info)
}

#[derive(Default)]
struct Builder {
    ctes: Vec<String>,
    range: Vec<RangeEntry>,
    params: Vec<ParamUse>,
    write: Option<Write>,
}

impl Builder {
    fn collect_ctes(&mut self, with: Option<&protobuf::WithClause>) {
        let Some(with) = with else { return };
        for cte in &with.ctes {
            if let Some(N::CommonTableExpr(cte)) = &cte.node {
                self.ctes.push(cte.ctename.clone());
            }
        }
    }

    fn select(&mut self, select: &protobuf::SelectStmt) -> StatementInfo {
        self.collect_ctes(select.with_clause.as_ref());
        if select.op != SetOperation::SetopNone as i32 || !select.values_lists.is_empty() {
            return StatementInfo::default();
        }
        for item in &select.from_clause {
            self.add_from_item(item, false);
        }
        let targets = self.targets(&select.target_list);
        if let Some(clause) = &select.where_clause {
            self.collect_params(clause);
        }
        if let Some(clause) = &select.having_clause {
            self.collect_params(clause);
        }
        self.finish(targets)
    }

    fn finish(&mut self, targets: Option<Vec<Target>>) -> StatementInfo {
        StatementInfo {
            range: std::mem::take(&mut self.range),
            targets,
            params: std::mem::take(&mut self.params),
            write: self.write.take(),
        }
    }

    fn set_write(&mut self, kind: WriteKind, var: &protobuf::RangeVar) {
        self.write = Some(Write {
            kind,
            relation: Relation {
                schema: (!var.schemaname.is_empty()).then(|| var.schemaname.clone()),
                name: var.relname.clone(),
            },
        });
    }

    fn column_ref(&self, node: &protobuf::Node) -> Option<(Option<usize>, String)> {
        let Some(N::ColumnRef(column)) = &node.node else {
            return None;
        };
        let fields: Vec<&str> = column
            .fields
            .iter()
            .map(|field| match &field.node {
                Some(N::String(s)) => Some(s.sval.as_str()),
                _ => None,
            })
            .collect::<Option<_>>()?;
        match fields.as_slice() {
            [column] => Some(((self.range.len() == 1).then_some(0), (*column).to_owned())),
            [.., qualifier, column] => {
                Some((Some(self.entry_named(qualifier)?), (*column).to_owned()))
            }
            _ => None,
        }
    }

    fn record_param(&mut self, column: &protobuf::Node, value: &protobuf::Node, any: bool) {
        if let (Some((entry, column)), Some(number)) =
            (self.column_ref(column), param_number(value))
        {
            self.params.push(ParamUse {
                number,
                entry,
                column,
                any,
            });
        }
    }

    /// Walks a WHERE / ON / HAVING expression for column-parameter comparisons.
    fn collect_params(&mut self, node: &protobuf::Node) {
        match &node.node {
            Some(N::BoolExpr(expr)) => {
                for arg in &expr.args {
                    self.collect_params(arg);
                }
            }
            Some(N::AExpr(expr)) => {
                let (Some(left), Some(right)) = (expr.lexpr.as_deref(), expr.rexpr.as_deref())
                else {
                    return;
                };
                let kind = expr.kind;
                if kind == AExprKind::AexprOp as i32
                    || kind == AExprKind::AexprDistinct as i32
                    || kind == AExprKind::AexprNotDistinct as i32
                {
                    self.record_param(left, right, false);
                    self.record_param(right, left, false);
                } else if kind == AExprKind::AexprOpAny as i32
                    || kind == AExprKind::AexprOpAll as i32
                {
                    self.record_param(left, right, true);
                } else if kind == AExprKind::AexprIn as i32
                    && let Some(N::List(list)) = &right.node
                {
                    for item in &list.items {
                        self.record_param(left, item, false);
                    }
                }
            }
            _ => {}
        }
    }

    fn returning(&mut self, clause: Option<&protobuf::ReturningClause>) -> StatementInfo {
        let targets = match clause {
            Some(clause) => self.targets(&clause.exprs),
            None => Some(Vec::new()),
        };
        self.finish(targets)
    }

    /// `INSERT INTO t (a, b) VALUES ($1, $2)` and `ON CONFLICT DO UPDATE SET a = $3`.
    fn insert_params(&mut self, insert: &protobuf::InsertStmt) {
        let columns: Vec<String> = insert
            .cols
            .iter()
            .filter_map(|col| match &col.node {
                Some(N::ResTarget(target)) => Some(target.name.clone()),
                _ => None,
            })
            .collect();
        if let Some(N::SelectStmt(select)) =
            insert.select_stmt.as_deref().and_then(|s| s.node.as_ref())
        {
            for row in &select.values_lists {
                if let Some(N::List(values)) = &row.node {
                    for (column, value) in columns.iter().zip(&values.items) {
                        if let Some(number) = param_number(value) {
                            self.params.push(ParamUse {
                                number,
                                entry: Some(0),
                                column: column.clone(),
                                any: false,
                            });
                        }
                    }
                }
            }
        }
        if let Some(conflict) = &insert.on_conflict_clause {
            self.assignments(&conflict.target_list);
        }
    }

    /// `SET col = $n` in UPDATE and ON CONFLICT DO UPDATE.
    fn assignments(&mut self, targets: &[protobuf::Node]) {
        for target in targets {
            if let Some(N::ResTarget(target)) = &target.node
                && target.indirection.is_empty()
                && let Some(number) = target.val.as_deref().and_then(param_number)
            {
                self.params.push(ParamUse {
                    number,
                    entry: Some(0),
                    column: target.name.clone(),
                    any: false,
                });
            }
        }
    }

    fn range_var(&mut self, var: &protobuf::RangeVar, nullable: bool) {
        let is_cte = var.schemaname.is_empty() && self.ctes.contains(&var.relname);
        let name = var
            .alias
            .as_ref()
            .map_or_else(|| var.relname.clone(), |alias| alias.aliasname.clone());
        self.range.push(RangeEntry {
            name,
            relation: (!is_cte).then(|| Relation {
                schema: (!var.schemaname.is_empty()).then(|| var.schemaname.clone()),
                name: var.relname.clone(),
            }),
            nullable,
        });
    }

    fn add_join(&mut self, join: &protobuf::JoinExpr, nullable: bool) {
        let kind = join.jointype;
        let left_nullable =
            nullable || kind == JoinType::JoinRight as i32 || kind == JoinType::JoinFull as i32;
        let right_nullable =
            nullable || kind == JoinType::JoinLeft as i32 || kind == JoinType::JoinFull as i32;
        if let Some(left) = &join.larg {
            self.add_from_item(left, left_nullable);
        }
        if let Some(right) = &join.rarg {
            self.add_from_item(right, right_nullable);
        }
    }

    fn add_from_item(&mut self, node: &protobuf::Node, nullable: bool) {
        match &node.node {
            Some(N::RangeVar(var)) => self.range_var(var, nullable),
            Some(N::JoinExpr(join)) => {
                // ON is read after both sides are in the range.
                self.add_join(join, nullable);
                if let Some(quals) = &join.quals {
                    self.collect_params(quals);
                }
            }
            Some(N::RangeSubselect(sub)) => self.range.push(RangeEntry {
                name: sub
                    .alias
                    .as_ref()
                    .map(|a| a.aliasname.clone())
                    .unwrap_or_default(),
                relation: None,
                nullable,
            }),
            Some(N::RangeFunction(func)) => self.range.push(RangeEntry {
                name: func
                    .alias
                    .as_ref()
                    .map(|a| a.aliasname.clone())
                    .unwrap_or_default(),
                relation: None,
                nullable,
            }),
            _ => self.range.push(RangeEntry {
                name: String::new(),
                relation: None,
                nullable,
            }),
        }
    }

    fn entry_named(&self, name: &str) -> Option<usize> {
        self.range.iter().position(|entry| entry.name == name)
    }

    fn targets(&self, list: &[protobuf::Node]) -> Option<Vec<Target>> {
        list.iter()
            .map(|node| match &node.node {
                Some(N::ResTarget(target)) => self.target(target.val.as_deref()?),
                _ => None,
            })
            .collect()
    }

    fn target(&self, value: &protobuf::Node) -> Option<Target> {
        if let Some(N::ColumnRef(column)) = &value.node {
            let fields: Vec<Option<&str>> = column
                .fields
                .iter()
                .map(|field| match &field.node {
                    Some(N::String(s)) => Some(s.sval.as_str()),
                    _ => None, // A_Star
                })
                .collect();
            return Some(match fields.as_slice() {
                [None] => Target::Star((0..self.range.len()).collect()),
                [Some(qualifier), None] => Target::Star(vec![self.entry_named(qualifier)?]),
                [Some(column)] => Target::Column {
                    entry: (self.range.len() == 1).then_some(0),
                    column: (*column).to_owned(),
                },
                [.., Some(qualifier), Some(column)] => Target::Column {
                    entry: Some(self.entry_named(qualifier)?),
                    column: (*column).to_owned(),
                },
                _ => return None,
            });
        }
        Some(Target::Expr {
            non_null: is_non_null(value),
        })
    }
}

/// `$n`, possibly under a cast (`$n::uuid`).
fn param_number(node: &protobuf::Node) -> Option<usize> {
    match &node.node {
        Some(N::ParamRef(param)) => usize::try_from(param.number).ok(),
        Some(N::TypeCast(cast)) => cast.arg.as_deref().and_then(param_number),
        _ => None,
    }
}

/// Expressions that can never evaluate to NULL, whatever the inputs.
fn is_non_null(node: &protobuf::Node) -> bool {
    match &node.node {
        Some(N::AConst(constant)) => !constant.isnull,
        Some(N::TypeCast(cast)) => cast.arg.as_deref().is_some_and(is_non_null),
        Some(N::CollateClause(collate)) => collate.arg.as_deref().is_some_and(is_non_null),
        Some(N::CoalesceExpr(coalesce)) => coalesce.args.iter().any(is_non_null),
        Some(N::NullTest(_)) | Some(N::BooleanTest(_)) | Some(N::SqlvalueFunction(_)) => true,
        Some(N::SubLink(link)) => link.sub_link_type == SubLinkType::ExistsSublink as i32,
        Some(N::CaseExpr(case)) => {
            case.defresult.as_deref().is_some_and(is_non_null)
                && case.args.iter().all(|when| match &when.node {
                    Some(N::CaseWhen(when)) => when.result.as_deref().is_some_and(is_non_null),
                    _ => false,
                })
        }
        Some(N::FuncCall(call)) => {
            let name = call
                .funcname
                .iter()
                .filter_map(|part| match &part.node {
                    Some(N::String(s)) => Some(s.sval.as_str()),
                    _ => None,
                })
                .next_back()
                .unwrap_or_default();
            NON_NULL_FUNCTIONS.contains(&name)
        }
        Some(N::ArrayExpr(_)) | Some(N::AArrayExpr(_)) | Some(N::RowExpr(_)) => true,
        _ => false,
    }
}

/// Functions that never return NULL (aggregates that return a value for an
/// empty input, window ranking functions and a few volatile generators).
const NON_NULL_FUNCTIONS: &[&str] = &[
    "count",
    "row_number",
    "rank",
    "dense_rank",
    "percent_rank",
    "cume_dist",
    "ntile",
    "now",
    "clock_timestamp",
    "statement_timestamp",
    "transaction_timestamp",
    "gen_random_uuid",
    "uuidv4",
    "uuidv7",
    "random",
    "nextval",
    "currval",
    "pg_backend_pid",
    "version",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, nullable: bool) -> RangeEntry {
        RangeEntry {
            name: name.into(),
            relation: Some(Relation {
                schema: None,
                name: name.into(),
            }),
            nullable,
        }
    }

    #[test]
    fn marks_the_nullable_side_of_outer_joins() {
        let info = analyze(
            "SELECT u.id, p.bio, c.name FROM users u LEFT JOIN profiles p ON p.user_id = u.id JOIN companies c ON c.id = u.company_id",
        )
        .unwrap();
        assert_eq!(
            info.range,
            vec![
                RangeEntry {
                    name: "u".into(),
                    relation: Some(Relation {
                        schema: None,
                        name: "users".into()
                    }),
                    nullable: false
                },
                RangeEntry {
                    name: "p".into(),
                    relation: Some(Relation {
                        schema: None,
                        name: "profiles".into()
                    }),
                    nullable: true
                },
                RangeEntry {
                    name: "c".into(),
                    relation: Some(Relation {
                        schema: None,
                        name: "companies".into()
                    }),
                    nullable: false
                },
            ]
        );
        assert_eq!(
            info.targets.unwrap(),
            vec![
                Target::Column {
                    entry: Some(0),
                    column: "id".into()
                },
                Target::Column {
                    entry: Some(1),
                    column: "bio".into()
                },
                Target::Column {
                    entry: Some(2),
                    column: "name".into()
                },
            ]
        );
    }

    #[test]
    fn right_full_and_nested_joins() {
        let info = analyze("SELECT * FROM a RIGHT JOIN b ON true FULL JOIN c ON true").unwrap();
        let nullable: Vec<bool> = info.range.iter().map(|e| e.nullable).collect();
        assert_eq!(nullable, [true, true, true]);
        assert_eq!(info.targets.unwrap(), vec![Target::Star(vec![0, 1, 2])]);

        // Everything inside a join on the nullable side is nullable.
        let info = analyze("SELECT a.* FROM a LEFT JOIN (b JOIN c ON true) ON true").unwrap();
        assert_eq!(
            info.range,
            vec![entry("a", false), entry("b", true), entry("c", true)]
        );
        assert_eq!(info.targets.unwrap(), vec![Target::Star(vec![0])]);
    }

    #[test]
    fn recognizes_non_null_expressions() {
        let info = analyze(
            "SELECT count(*), coalesce(x, 0), x::text, exists(select 1), 'a', NULL, max(x), \
             CASE WHEN x THEN 1 ELSE 2 END, CASE WHEN x THEN 1 END, now(), CURRENT_DATE, x IS NULL FROM t",
        )
        .unwrap();
        let non_null: Vec<bool> = info
            .targets
            .unwrap()
            .iter()
            .map(|t| matches!(t, Target::Expr { non_null: true }))
            .collect();
        assert_eq!(
            non_null,
            [
                true, true, false, true, true, false, false, true, false, true, true, true
            ]
        );
    }

    #[test]
    fn ctes_are_not_relations_and_set_operations_are_opaque() {
        let info = analyze("WITH x AS (SELECT 1) SELECT * FROM x JOIN public.t ON true").unwrap();
        assert_eq!(info.range[0].relation, None);
        assert_eq!(
            info.range[1].relation,
            Some(Relation {
                schema: Some("public".into()),
                name: "t".into()
            })
        );
        assert_eq!(analyze("SELECT 1 UNION SELECT 2").unwrap().targets, None);
    }

    fn uses(info: &StatementInfo) -> Vec<(usize, Option<usize>, &str, bool)> {
        info.params
            .iter()
            .map(|p| (p.number, p.entry, p.column.as_str(), p.any))
            .collect()
    }

    #[test]
    fn finds_parameter_columns() {
        let info = analyze(
            "SELECT u.id FROM users u JOIN posts p ON p.author_id = $3 WHERE u.id = $1::uuid AND ($2 = p.id OR p.id = ANY($4)) AND u.team_id IN ($5, $6)",
        )
        .unwrap();
        assert_eq!(
            uses(&info),
            [
                (3, Some(1), "author_id", false),
                (1, Some(0), "id", false),
                (2, Some(1), "id", false),
                (4, Some(1), "id", true),
                (5, Some(0), "team_id", false),
                (6, Some(0), "team_id", false),
            ]
        );

        let info = analyze(
            "INSERT INTO posts (id, author_id, title) VALUES ($1, $2, 'x') ON CONFLICT (id) DO UPDATE SET author_id = $3",
        )
        .unwrap();
        assert_eq!(
            uses(&info),
            [
                (1, Some(0), "id", false),
                (2, Some(0), "author_id", false),
                (3, Some(0), "author_id", false),
            ]
        );

        let info = analyze("UPDATE posts SET author_id = $1 WHERE id = $2").unwrap();
        assert_eq!(
            uses(&info),
            [(1, Some(0), "author_id", false), (2, Some(0), "id", false)]
        );
        let info = analyze("DELETE FROM posts WHERE id = $1").unwrap();
        assert_eq!(uses(&info), [(1, Some(0), "id", false)]);
        assert_eq!(
            info.write,
            Some(Write {
                kind: WriteKind::Delete,
                relation: Relation {
                    schema: None,
                    name: "posts".into()
                }
            })
        );
        assert_eq!(analyze("SELECT 1").unwrap().write, None);
    }

    #[test]
    fn returning_lists() {
        let info =
            analyze("UPDATE users SET a = 1 FROM teams t WHERE true RETURNING users.*, t.name, 1")
                .unwrap();
        assert_eq!(
            info.targets.unwrap(),
            vec![
                Target::Star(vec![0]),
                Target::Column {
                    entry: Some(1),
                    column: "name".into()
                },
                Target::Expr { non_null: true },
            ]
        );
        let info = analyze("DELETE FROM users").unwrap();
        assert_eq!(info.targets, Some(vec![]));
    }
}
