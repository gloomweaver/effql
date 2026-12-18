//! Integration tests against a real Postgres. Set EFFQL_TEST_DATABASE_URL to run them,
//! for example `postgres://postgres:postgres@127.0.0.1:54329/postgres`.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use effql::types::AnalyzedField;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    dir: tempfile::TempDir,
    admin_url: String,
    schema: String,
}

impl Fixture {
    /// Creates an isolated schema and a project directory whose config points at it.
    fn new(setup_sql: &str, queries_sql: &str) -> Option<Self> {
        let Ok(admin_url) = std::env::var("EFFQL_TEST_DATABASE_URL") else {
            eprintln!("skipped: set EFFQL_TEST_DATABASE_URL to run Postgres integration tests");
            return None;
        };
        let schema = format!(
            "effql_test_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );

        let mut client = postgres::Client::connect(&admin_url, postgres::NoTls).unwrap();
        client
            .batch_execute(&format!(
                "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}; SET search_path TO {schema}; {setup_sql}"
            ))
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let separator = if admin_url.contains('?') { '&' } else { '?' };
        let url = format!("{admin_url}{separator}options=-c%20search_path%3D{schema}");
        std::fs::write(
            dir.path().join("effql.toml"),
            format!(
                "queries = [\"./sql/*.sql\"]\nout_dir = \"./generated\"\n\n[db]\nurl = \"{url}\"\n"
            ),
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("sql")).unwrap();
        std::fs::write(dir.path().join("sql/queries.sql"), queries_sql).unwrap();

        Some(Self {
            dir,
            admin_url,
            schema,
        })
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn analyze(&self) -> anyhow::Result<Vec<effql::types::AnalyzedQuery>> {
        let config = effql::config::load_config(self.path(), None)?;
        let queries = effql::query::load_queries(&config)?;
        let mut client = effql::db::connect(config.db_url()?)?;
        let described = effql::describe::describe_queries(&mut client, &queries)?;
        effql::analyze::analyze_queries(&config, &queries, &described)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(mut client) = postgres::Client::connect(&self.admin_url, postgres::NoTls) {
            let _ = client.batch_execute(&format!("DROP SCHEMA IF EXISTS {} CASCADE", self.schema));
        }
    }
}

const USERS_TABLE: &str = "
CREATE TYPE mood AS ENUM ('happy', 'sad');
-- RowDescription reports domain columns by their base type.
CREATE DOMAIN email AS text;
CREATE TABLE users (
  id uuid PRIMARY KEY,
  email email NOT NULL,
  bio text,
  tags text[] NOT NULL DEFAULT '{}',
  mood mood,
  created_at timestamptz NOT NULL
);
CREATE TABLE audit (n bigint NOT NULL);
CREATE FUNCTION log_insert() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN INSERT INTO audit VALUES (1); RETURN NEW; END $$;
CREATE TRIGGER users_audit AFTER INSERT ON users FOR EACH ROW EXECUTE FUNCTION log_insert();
";

fn field(name: &str, nullable: bool, pg_type: &str, ts_type: &str, schema: &str) -> AnalyzedField {
    AnalyzedField {
        name: name.into(),
        nullable,
        pg_type: pg_type.into(),
        ts_type: ts_type.into(),
        schema: schema.into(),
    }
}

#[test]
fn analyzes_crud_queries_and_generates_module() {
    let Some(fixture) = Fixture::new(
        USERS_TABLE,
        "-- name: CreateUser :one
INSERT INTO users (id, email, bio, tags, mood, created_at)
VALUES (@id, @email, @bio, @tags, @mood, now())
RETURNING id, email, bio, tags, mood, created_at;

-- name: GetUser :one
SELECT id, email, bio, tags, mood, created_at
FROM users
WHERE id = @id::uuid;

-- name: ListUsers :many
SELECT id, email, bio, tags, mood, created_at
FROM users
WHERE email <> 'nobody@example.com'
ORDER BY created_at DESC;

-- name: CountUsers :one
SELECT count(*) AS total FROM users;

-- name: DeleteUser :exec
DELETE FROM users
WHERE id = @id;
",
    ) else {
        return;
    };

    let analyzed = fixture.analyze().unwrap();
    let names: Vec<&str> = analyzed.iter().map(|q| q.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "CreateUser",
            "GetUser",
            "ListUsers",
            "CountUsers",
            "DeleteUser"
        ]
    );

    let user_fields = vec![
        field(
            "id",
            false,
            "uuid",
            "string",
            "Schema.String.check(Schema.isGUID())",
        ),
        field("email", false, "text", "string", "Schema.String"),
        field(
            "bio",
            true,
            "text",
            "string | null",
            "Schema.NullOr(Schema.String)",
        ),
        field(
            "tags",
            false,
            "_text",
            "ReadonlyArray<string>",
            "Schema.Array(Schema.String)",
        ),
        field(
            "mood",
            true,
            "mood",
            "\"happy\" | \"sad\" | null",
            "Schema.NullOr(Schema.Literals([\"happy\", \"sad\"]))",
        ),
        field("created_at", false, "timestamptz", "Date", "Schema.Date"),
    ];
    assert_eq!(analyzed[0].fields, user_fields);
    assert_eq!(analyzed[1].fields, user_fields);
    assert_eq!(analyzed[2].fields, user_fields);
    assert_eq!(
        analyzed[3].fields,
        vec![field("total", false, "int8", "bigint", "Schema.BigInt")]
    );
    assert!(analyzed[4].fields.is_empty());

    // Parameter types are inferred by Postgres, without casts.
    let create_params: Vec<(&str, &str)> = analyzed[0]
        .params
        .iter()
        .map(|p| (p.name.as_str(), p.schema.as_str()))
        .collect();
    assert_eq!(
        create_params,
        [
            ("id", "Schema.String.check(Schema.isGUID())"),
            ("email", "Schema.String"),
            ("bio", "Schema.String"),
            ("tags", "Schema.Array(Schema.String)"),
            ("mood", "Schema.Literals([\"happy\", \"sad\"])"),
        ]
    );
    assert_eq!(analyzed[4].params[0].pg_type, "uuid");

    // Analysis prepares statements and never executes them: the insert trigger did not fire.
    let mut client = postgres::Client::connect(&fixture.admin_url, postgres::NoTls).unwrap();
    let audit: i64 = client
        .query_one(
            &format!("SELECT count(*) FROM {}.audit", fixture.schema),
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(audit, 0);

    let result = effql::generate(fixture.path(), None, None).unwrap();
    assert_eq!(result.query_count, 5);
    let output = std::fs::read_to_string(&result.out_file).unwrap();
    assert!(output.contains("export const createUser = SqlSchema.findOne"));
    assert!(output.contains(
        "sql.unsafe(createUserSql, [request.id, request.email, request.bio, request.tags, request.mood])"
    ));
    assert!(output.contains("export const listUsers = SqlSchema.findAll"));
    assert!(output.contains("'nobody@example.com'"));
    assert!(output.contains("export const deleteUser = SqlSchema.void"));

    assert!(matches!(
        effql::check(fixture.path(), None, None).unwrap(),
        effql::CheckOutcome::UpToDate(_)
    ));
    std::fs::write(&result.out_file, "stale").unwrap();
    assert!(matches!(
        effql::check(fixture.path(), None, None).unwrap(),
        effql::CheckOutcome::Stale { .. }
    ));
}

#[test]
fn reports_invalid_exec_queries_with_location() {
    let Some(fixture) = Fixture::new(
        USERS_TABLE,
        "-- name: GetUser :one
SELECT id FROM users WHERE id = @id;

-- name: DeleteUser :exec
DELETE FROM userz WHERE id = @id;
",
    ) else {
        return;
    };

    let error = format!("{:#}", fixture.analyze().unwrap_err());
    assert!(
        error.contains("queries.sql:4: DeleteUser: relation \"userz\" does not exist"),
        "{error}"
    );
}

#[test]
fn rejects_row_modes_without_columns() {
    let Some(fixture) = Fixture::new(
        USERS_TABLE,
        "-- name: DeleteUser :one
DELETE FROM users WHERE id = @id;
",
    ) else {
        return;
    };

    let error = format!("{:#}", fixture.analyze().unwrap_err());
    assert!(
        error.contains("DeleteUser is :one but returns no columns"),
        "{error}"
    );
}

/// A project whose schema comes from `migrations/` instead of a live database.
fn migrations_project(admin_url: &str, migrations: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    // db.url points at a database that does not exist: with migrations the
    // schema comes from a scratch database created on shadow_url's server.
    std::fs::write(
        dir.path().join("effql.toml"),
        format!(
            "queries = [\"./sql/*.sql\"]\nout_dir = \"./generated\"\nmigrations = \"./migrations\"\n\n[db]\nurl = \"postgres://nobody@127.0.0.1:1/none\"\nshadow_url = \"{admin_url}\"\n"
        ),
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("sql")).unwrap();
    std::fs::write(
        dir.path().join("sql/queries.sql"),
        "-- name: GetUser :maybeOne\nSELECT id, email FROM users WHERE id = @id;\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("migrations")).unwrap();
    for (name, sql) in migrations {
        std::fs::write(dir.path().join("migrations").join(name), sql).unwrap();
    }
    dir
}

/// Serializes the migration tests so the scratch-database leak count is exact.
static SHADOW_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn shadow_databases(admin_url: &str) -> i64 {
    let mut client = postgres::Client::connect(admin_url, postgres::NoTls).unwrap();
    client
        .query_one(
            &format!(
                "SELECT count(*) FROM pg_database WHERE datname LIKE 'effql_shadow_{}_%'",
                std::process::id()
            ),
            &[],
        )
        .unwrap()
        .get(0)
}

#[test]
fn check_detects_schema_drift_from_migrations() {
    let Ok(admin_url) = std::env::var("EFFQL_TEST_DATABASE_URL") else {
        eprintln!("skipped: set EFFQL_TEST_DATABASE_URL to run Postgres integration tests");
        return;
    };
    let _guard = SHADOW_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = migrations_project(
        &admin_url,
        &[
            (
                "0001_create_users.sql",
                "CREATE TABLE users (id uuid PRIMARY KEY, email text);",
            ),
            (
                "0002_email_not_null.sql",
                "ALTER TABLE users ALTER COLUMN email SET NOT NULL;",
            ),
        ],
    );

    let result = effql::generate(dir.path(), None, None).unwrap();
    assert_eq!(result.source, effql::SchemaSource::Migrations);
    assert_eq!(result.migration_count, 2);
    let output = std::fs::read_to_string(&result.out_file).unwrap();
    assert!(output.contains("email: Schema.String"), "{output}");
    assert!(matches!(
        effql::check(dir.path(), None, None).unwrap(),
        effql::CheckOutcome::UpToDate(_)
    ));

    // Someone adds a migration that changes the table but does not regenerate.
    std::fs::write(
        dir.path().join("migrations/0003_email_nullable.sql"),
        "ALTER TABLE users ALTER COLUMN email DROP NOT NULL;",
    )
    .unwrap();
    match effql::check(dir.path(), None, None).unwrap() {
        effql::CheckOutcome::Stale { diff, .. } => {
            assert!(diff.contains("-  email: Schema.String"), "{diff}");
            assert!(
                diff.contains("+  email: Schema.NullOr(Schema.String)"),
                "{diff}"
            );
        }
        _ => panic!("drift was not detected"),
    }

    // A migration that drops a queried column fails analysis outright.
    std::fs::write(
        dir.path().join("migrations/0004_drop_email.sql"),
        "ALTER TABLE users DROP COLUMN email;",
    )
    .unwrap();
    let error = format!("{:#}", effql::check(dir.path(), None, None).err().unwrap());
    assert!(error.contains("schema built from migrations"), "{error}");
    assert!(error.contains("GetUser"), "{error}");

    assert_eq!(shadow_databases(&admin_url), 0, "scratch databases leaked");
}

#[test]
fn reports_the_failing_migration() {
    let Ok(admin_url) = std::env::var("EFFQL_TEST_DATABASE_URL") else {
        return;
    };
    let _guard = SHADOW_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = migrations_project(
        &admin_url,
        &[(
            "0001_create_users.sql",
            "CREATE TABLE users (id uuid PRIMARY KEY, email text);\nSELECT * FROM userz;",
        )],
    );
    let error = format!("{:#}", effql::check(dir.path(), None, None).err().unwrap());
    assert!(error.contains("0001_create_users.sql failed"), "{error}");
    assert!(error.contains("line 2"), "{error}");
    assert_eq!(shadow_databases(&admin_url), 0, "scratch databases leaked");
}

const PROFILES: &str = "
CREATE TABLE users (id uuid PRIMARY KEY, email text NOT NULL);
CREATE TABLE profiles (
  user_id uuid NOT NULL REFERENCES users (id),
  bio text NOT NULL,
  website text
);
";

fn nullability(fixture: &Fixture) -> Vec<Vec<(String, bool)>> {
    fixture
        .analyze()
        .unwrap()
        .into_iter()
        .map(|q| q.fields.into_iter().map(|f| (f.name, f.nullable)).collect())
        .collect()
}

fn cols(list: &[(&str, bool)]) -> Vec<(String, bool)> {
    list.iter().map(|(n, b)| ((*n).to_owned(), *b)).collect()
}

#[test]
fn infers_nullability_from_outer_joins_and_expressions() {
    let Some(fixture) = Fixture::new(
        PROFILES,
        r#"-- name: Qualified :many
SELECT u.id, u.email, p.bio, p.website FROM users u LEFT JOIN profiles p ON p.user_id = u.id;

-- name: Unqualified :many
SELECT email, bio FROM users LEFT JOIN profiles ON user_id = id;

-- name: Star :many
SELECT * FROM users u LEFT OUTER JOIN profiles p ON p.user_id = u.id;

-- name: RightJoin :many
SELECT u.email, p.bio FROM users u RIGHT JOIN profiles p ON p.user_id = u.id;

-- name: Inner :many
SELECT u.email, p.bio FROM users u JOIN profiles p ON p.user_id = u.id;

-- name: Expressions :one
SELECT count(*) AS total, coalesce(max(email), '') AS last, max(email) AS maybe_last,
  exists(SELECT 1 FROM profiles) AS any, 1 AS one
FROM users;

-- name: Overrides :many
SELECT u.email AS "email?", p.bio AS "bio!", p.website
FROM users u LEFT JOIN profiles p ON p.user_id = u.id;
"#,
    ) else {
        return;
    };

    assert_eq!(
        nullability(&fixture),
        vec![
            cols(&[
                ("id", false),
                ("email", false),
                ("bio", true),
                ("website", true)
            ]),
            cols(&[("email", false), ("bio", true)]),
            cols(&[
                ("id", false),
                ("email", false),
                ("user_id", true),
                ("bio", true),
                ("website", true)
            ]),
            cols(&[("email", true), ("bio", false)]),
            cols(&[("email", false), ("bio", false)]),
            cols(&[
                ("total", false),
                ("last", false),
                ("maybe_last", true),
                ("any", false),
                ("one", false)
            ]),
            cols(&[("email", true), ("bio", false), ("website", true)]),
        ]
    );

    // The override suffix is not part of the SQL that runs.
    let result = effql::generate(fixture.path(), None, None).unwrap();
    let output = std::fs::read_to_string(&result.out_file).unwrap();
    assert!(
        output.contains(r#"String.raw`SELECT u.email AS "email", p.bio AS "bio", p.website"#),
        "{output}"
    );
    assert!(output.contains("  bio: Schema.String,"), "{output}");
}

#[test]
fn prepares_an_offline_cache_and_generates_without_a_database() {
    let Some(fixture) = Fixture::new(
        USERS_TABLE,
        "-- name: GetUser :maybeOne\nSELECT id, email, mood FROM users WHERE id = @id;\n",
    ) else {
        return;
    };
    let online = effql::generate(fixture.path(), None, None).unwrap();
    let online_module = std::fs::read_to_string(&online.out_file).unwrap();

    let prepared = effql::prepare(fixture.path(), None, None).unwrap();
    assert_eq!((prepared.query_count, prepared.written), (1, 1));
    let files: Vec<_> = std::fs::read_dir(fixture.path().join(".effql"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(files.len(), 1);
    assert!(files[0].starts_with("query-") && files[0].ends_with(".json"));

    // Point db.url at a server that does not exist: offline generation must not connect.
    let config = fixture.path().join("effql.toml");
    let toml = std::fs::read_to_string(&config).unwrap();
    let offline_toml = toml
        .lines()
        .map(|line| {
            if line.starts_with("url = ") {
                "url = \"postgres://nobody@127.0.0.1:1/none\""
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&config, &offline_toml).unwrap();
    let offline = effql::generate(fixture.path(), None, Some(effql::SchemaSource::Cache)).unwrap();
    assert_eq!(offline.source, effql::SchemaSource::Cache);
    assert_eq!(
        std::fs::read_to_string(&offline.out_file).unwrap(),
        online_module
    );
    assert!(matches!(
        effql::check(fixture.path(), None, Some(effql::SchemaSource::Cache)).unwrap(),
        effql::CheckOutcome::UpToDate(_)
    ));

    // A new query that was never prepared fails offline with a hint.
    std::fs::write(&config, &toml).unwrap();
    std::fs::write(
        fixture.path().join("sql/queries.sql"),
        "-- name: GetUser :maybeOne\nSELECT id, email, mood FROM users WHERE id = @id;\n\n-- name: CountUsers :one\nSELECT count(*) AS n FROM users;\n",
    )
    .unwrap();
    let error = format!(
        "{:#}",
        effql::generate(fixture.path(), None, Some(effql::SchemaSource::Cache))
            .err()
            .unwrap()
    );
    assert!(
        error.contains("CountUsers is not in the query cache"),
        "{error}"
    );

    // Online check: module regenerated, but the cache was not prepared again.
    effql::generate(fixture.path(), None, None).unwrap();
    match effql::check(fixture.path(), None, None).unwrap() {
        effql::CheckOutcome::StaleCache { problems, .. } => {
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(problems[0].contains("CountUsers"), "{problems:?}");
        }
        _ => panic!("stale cache was not detected"),
    }

    // A schema change makes the cached description stale too.
    effql::prepare(fixture.path(), None, None).unwrap();
    let mut client = postgres::Client::connect(&fixture.admin_url, postgres::NoTls).unwrap();
    client
        .batch_execute(&format!(
            "ALTER TABLE {}.users ALTER COLUMN mood SET NOT NULL",
            fixture.schema
        ))
        .unwrap();
    assert!(matches!(
        effql::check(fixture.path(), None, None).unwrap(),
        effql::CheckOutcome::Stale { .. }
    ));
}

const BLOG: &str = "
CREATE DOMAIN email AS text CHECK (VALUE LIKE '%@%');
CREATE TABLE users (id uuid PRIMARY KEY, email email NOT NULL);
CREATE TABLE posts (
  id bigint PRIMARY KEY,
  author_id uuid NOT NULL REFERENCES users (id),
  editor_id uuid REFERENCES users (id)
);
CREATE TABLE comments (id bigint PRIMARY KEY, post_id bigint NOT NULL REFERENCES posts (id));
";

#[test]
fn brands_keys_through_foreign_keys_and_domains() {
    let Some(fixture) = Fixture::new(
        BLOG,
        "-- name: GetPost :one
SELECT p.id, p.author_id, p.editor_id, u.email
FROM posts p JOIN users u ON u.id = p.author_id
WHERE p.id = @id;

-- name: PostsByAuthors :many
SELECT id FROM posts WHERE author_id = ANY(@authors);

-- name: CreatePost :one
INSERT INTO posts (id, author_id) VALUES (@id, @author) RETURNING *;

-- name: CommentsForPost :many
SELECT c.id, c.post_id FROM comments c WHERE c.post_id = @post;

-- name: CreateUser :exec
INSERT INTO users (id, email) VALUES (@id, @email);
",
    ) else {
        return;
    };
    let config = fixture.path().join("effql.toml");
    let toml = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        toml.replace(
            "out_dir = \"./generated\"\n",
            "out_dir = \"./generated\"\nbrands = [\"keys\", \"domains\"]\n\n[brand_names]\n\"comments.id\" = \"CommentKey\"\n",
        ),
    )
    .unwrap();

    let analyzed = fixture.analyze().unwrap();
    let schemas = |q: &effql::types::AnalyzedQuery| -> Vec<String> {
        q.fields
            .iter()
            .map(|f| format!("{}: {}", f.name, f.schema))
            .chain(
                q.params
                    .iter()
                    .map(|p| format!("@{}: {}", p.name, p.schema)),
            )
            .collect()
    };
    assert_eq!(
        schemas(&analyzed[0]),
        [
            "id: PostId",
            "author_id: UserId",
            "editor_id: Schema.NullOr(UserId)",
            "email: Email",
            "@id: PostId"
        ]
    );
    assert_eq!(
        schemas(&analyzed[1]),
        ["id: PostId", "@authors: Schema.Array(UserId)"]
    );
    assert_eq!(
        schemas(&analyzed[2]),
        [
            "id: PostId",
            "author_id: UserId",
            "editor_id: Schema.NullOr(UserId)",
            "@id: PostId",
            "@author: UserId"
        ]
    );
    assert_eq!(
        schemas(&analyzed[3]),
        ["id: CommentKey", "post_id: PostId", "@post: PostId"]
    );
    assert_eq!(schemas(&analyzed[4]), ["@id: UserId", "@email: Email"]);

    let result = effql::generate(fixture.path(), None, None).unwrap();
    let output = std::fs::read_to_string(&result.out_file).unwrap();
    for line in [
        "export const CommentKey = Schema.BigInt.pipe(Schema.brand(\"CommentKey\"));",
        "export const Email = Schema.String.pipe(Schema.brand(\"Email\"));",
        "export const PostId = Schema.BigInt.pipe(Schema.brand(\"PostId\"));",
        "export const UserId = Schema.String.check(Schema.isGUID()).pipe(Schema.brand(\"UserId\"));",
        "export type UserId = Schema.Schema.Type<typeof UserId>;",
    ] {
        assert!(output.contains(line), "missing {line}\n{output}");
    }

    // The cache keeps what brands need, so offline output is identical.
    effql::prepare(fixture.path(), None, None).unwrap();
    let offline = effql::render(fixture.path(), None, Some(effql::SchemaSource::Cache)).unwrap();
    assert_eq!(offline.1, output);
}

#[test]
fn collects_the_constraints_a_write_can_violate() {
    let Some(fixture) = Fixture::new(
        &format!(
            "{BLOG}
CREATE TABLE likes (
  post_id bigint REFERENCES posts (id) ON DELETE CASCADE,
  amount int4 CHECK (amount > 0)
);"
        ),
        "-- name: CreatePost :one
INSERT INTO posts (id, author_id) VALUES (@id, @author) RETURNING id;

-- name: DeletePost :exec
DELETE FROM posts WHERE id = @id;

-- name: RenameUser :exec
UPDATE users SET id = @new_id WHERE id = @id;

-- name: ListPosts :many
SELECT id FROM posts;
",
    ) else {
        return;
    };
    let config = fixture.path().join("effql.toml");
    let toml = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        toml.replace(
            "out_dir = \"./generated\"\n",
            "out_dir = \"./generated\"\nconstraint_errors = true\n",
        ),
    )
    .unwrap();

    let analyzed = fixture.analyze().unwrap();
    let errors = |q: &effql::types::AnalyzedQuery| -> Vec<String> {
        q.constraint_errors
            .iter()
            .map(|e| format!("{}.{} {}", e.table, e.constraint, e.class_name))
            .collect()
    };
    assert_eq!(
        errors(&analyzed[0]),
        [
            "posts.posts_author_id_fkey PostsAuthorIdFkeyViolation",
            "posts.posts_editor_id_fkey PostsEditorIdFkeyViolation",
            "posts.posts_pkey PostsPkeyViolation",
        ]
    );
    // A DELETE can only break foreign keys that point at the table without
    // ON DELETE CASCADE.
    assert_eq!(
        errors(&analyzed[1]),
        ["comments.comments_post_id_fkey CommentsPostIdFkeyViolation"]
    );
    assert_eq!(
        errors(&analyzed[2]),
        [
            "posts.posts_author_id_fkey PostsAuthorIdFkeyViolation",
            "posts.posts_editor_id_fkey PostsEditorIdFkeyViolation",
            "users.users_pkey UsersPkeyViolation",
        ]
    );
    assert!(errors(&analyzed[3]).is_empty());

    let module = effql::generator::render_effect_module(&analyzed);
    assert!(module.contains("import { Effect, Schema } from \"effect\";"));
    assert!(module.contains(
        "export class PostsPkeyViolation extends Schema.TaggedError<PostsPkeyViolation>()(\"PostsPkeyViolation\", EffqlConstraintFields) {}"
    ));
    assert!(module.contains("const createPostQuery = SqlSchema.findOne({"));
    assert!(module.contains("\"comments.comments_post_id_fkey\": CommentsPostIdFkeyViolation,"));
    assert!(module.contains("export const listPosts = SqlSchema.findAll({"));
}

#[test]
fn check_plans_reports_scans_no_index_serves() {
    let Some(fixture) = Fixture::new(
        BLOG,
        "-- name: GetPost :one
SELECT id FROM posts WHERE id = @id;

-- name: PostsByEditor :many
SELECT id FROM posts WHERE editor_id = @editor;

-- name: AuthorsOfPosts :many
SELECT u.email FROM users u JOIN posts p ON p.author_id = u.id WHERE u.id = @id;

-- name: AllPosts :many
SELECT id FROM posts;

-- name: PostsByEditorAllowed :many
-- effql:allow-seq-scan
SELECT id FROM posts WHERE editor_id = @editor;

-- name: DeleteByEditor :exec
DELETE FROM posts WHERE editor_id = @editor;
",
    ) else {
        return;
    };
    let options = effql::Options {
        source: Some(effql::SchemaSource::Database),
        check_plans: true,
    };
    let (result, _) = effql::render(fixture.path(), None, options).unwrap();
    let found: Vec<(String, String)> = result
        .plan_warnings
        .iter()
        .map(|w| (w.query.clone(), w.message.clone()))
        .collect();
    let names: Vec<&str> = found.iter().map(|(q, _)| q.as_str()).collect();
    assert_eq!(
        names,
        ["PostsByEditor", "AuthorsOfPosts", "DeleteByEditor"],
        "{found:#?}"
    );
    assert!(
        found[0].1.contains("posts with filter (editor_id = $1)"),
        "{found:#?}"
    );
    // The join condition turns into a filter on posts.author_id.
    assert!(
        found[1].1.contains("posts with filter (author_id = $1)"),
        "{found:#?}"
    );

    // The offline cache has no database to EXPLAIN against.
    let offline = effql::Options {
        source: Some(effql::SchemaSource::Cache),
        check_plans: true,
    };
    let Err(error) = effql::render(fixture.path(), None, offline) else {
        panic!("--check-plans read the offline cache");
    };
    assert!(error.to_string().contains("--check-plans needs a database"));
}

#[test]
fn per_file_layout_writes_one_module_per_sql_file() {
    let Some(fixture) = Fixture::new(
        BLOG,
        "-- name: GetUser :one\nSELECT id, email FROM users WHERE id = @id;\n",
    ) else {
        return;
    };
    std::fs::write(
        fixture.path().join("sql/posts.sql"),
        "-- name: DeletePosts :execrows\nDELETE FROM posts WHERE id IN (@ids[]);\n",
    )
    .unwrap();
    let config = fixture.path().join("effql.toml");
    let toml = std::fs::read_to_string(&config).unwrap();
    let per_file = toml.replace(
        "out_dir = \"./generated\"\n",
        "out_dir = \"./generated\"\nlayout = \"per-file\"\nbrands = [\"keys\"]\n",
    );
    std::fs::write(&config, &per_file).unwrap();

    let result = effql::generate(fixture.path(), None, None).unwrap();
    let out = fixture.path().join("generated");
    let mut names: Vec<String> = result
        .files
        .iter()
        .map(|p| p.strip_prefix(&out).unwrap().display().to_string())
        .collect();
    names.sort();
    assert_eq!(names, ["index.ts", "posts.ts", "queries.ts", "shared.ts"]);
    let index = std::fs::read_to_string(out.join("index.ts")).unwrap();
    assert!(
        index.contains("export * from \"./shared.js\";\nexport * from \"./posts.js\";"),
        "{index}"
    );
    let posts = std::fs::read_to_string(out.join("posts.ts")).unwrap();
    assert!(
        posts.contains("import { PostId } from \"./shared.js\";"),
        "{posts}"
    );
    assert!(posts.contains("ids: Schema.Array(PostId),"), "{posts}");
    assert!(
        posts.contains("Effect.map((result) => result.rows),"),
        "{posts}"
    );
    assert!(matches!(
        effql::check(fixture.path(), None, None).unwrap(),
        effql::CheckOutcome::UpToDate(_)
    ));

    // Back to one module: check flags the leftover files, generate removes them.
    std::fs::write(&config, &toml).unwrap();
    let effql::CheckOutcome::Stale { diff, .. } = effql::check(fixture.path(), None, None).unwrap()
    else {
        panic!("leftover per-file modules not reported");
    };
    assert!(diff.contains("posts.ts is no longer generated"), "{diff}");
    effql::generate(fixture.path(), None, None).unwrap();
    let mut left: Vec<String> = std::fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["index.ts"]);
}

#[test]
fn watch_regenerates_when_a_query_changes() {
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc;
    use std::time::Duration;

    let Some(fixture) = Fixture::new(
        BLOG,
        "-- name: GetUser :one\nSELECT id FROM users WHERE id = @id;\n",
    ) else {
        return;
    };
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_effql"))
        .args(["generate", "--watch"])
        .current_dir(fixture.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let tx2 = tx.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = tx2.send(line);
        }
    });
    let wait_for = |needle: &str| {
        let mut seen = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(20)) {
                Ok(line) if line.contains(needle) => return line,
                Ok(line) => seen.push(line),
                Err(_) => panic!("no line containing {needle:?}; got {seen:#?}"),
            }
        }
    };

    wait_for("Generated 1 queries");
    wait_for("Watching");
    let queries = fixture.path().join("sql/queries.sql");
    std::fs::write(
        &queries,
        "-- name: GetUser :one\nSELECT id, email FROM users WHERE id = @id;\n\n-- name: ListUsers :many\nSELECT id FROM users;\n",
    )
    .unwrap();
    wait_for("Generated 2 queries");
    // A broken query is reported and the watch keeps going.
    std::fs::write(&queries, "-- name: Broken :one\nSELECT nope FROM users;\n").unwrap();
    wait_for("Broken");
    wait_for("Watching");
    std::fs::write(&queries, "-- name: GetUser :one\nSELECT 1 AS one;\n").unwrap();
    wait_for("Generated 1 queries");
    child.kill().unwrap();
    child.wait().unwrap();

    let module = std::fs::read_to_string(fixture.path().join("generated/index.ts")).unwrap();
    assert!(module.contains("one: Schema.Number"), "{module}");
}
