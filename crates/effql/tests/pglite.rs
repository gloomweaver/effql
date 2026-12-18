//! The PGlite shadow database. Needs Node.js and `vp install` (for
//! @electric-sql/pglite in packages/cli); set EFFQL_TEST_PGLITE=1 to run.

fn enabled() -> bool {
    let on = std::env::var("EFFQL_TEST_PGLITE").is_ok_and(|v| v == "1");
    if !on {
        eprintln!("skipped: set EFFQL_TEST_PGLITE=1 (after vp install) to run PGlite tests");
    }
    on
}

fn project(extra_config: &str, migrations: &[(&str, &str)], queries: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    // No db.url at all: the schema comes from migrations applied in PGlite.
    std::fs::write(
        dir.path().join("effql.toml"),
        format!(
            "queries = [\"./sql/*.sql\"]\nout_dir = \"./generated\"\nmigrations = \"./migrations\"\n{extra_config}"
        ),
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("sql")).unwrap();
    std::fs::write(dir.path().join("sql/queries.sql"), queries).unwrap();
    std::fs::create_dir_all(dir.path().join("migrations")).unwrap();
    for (name, sql) in migrations {
        std::fs::write(dir.path().join("migrations").join(name), sql).unwrap();
    }
    dir
}

#[test]
fn generates_from_migrations_in_pglite() {
    if !enabled() {
        return;
    }
    let dir = project(
        "[shadow]\nextensions = [\"ltree\"]\n",
        &[
            (
                "0001_init.sql",
                "CREATE EXTENSION ltree;\nCREATE TYPE mood AS ENUM ('happy', 'sad');\n\
                 CREATE TABLE users (id uuid PRIMARY KEY, email text NOT NULL, mood mood, path ltree);",
            ),
            (
                "0002_profiles.sql",
                "CREATE TABLE profiles (user_id uuid NOT NULL REFERENCES users (id), bio text NOT NULL);",
            ),
        ],
        "-- name: ListUsers :many\n\
         SELECT u.id, u.email, u.mood, u.path, p.bio FROM users u LEFT JOIN profiles p ON p.user_id = u.id;\n\n\
         -- name: CreateUser :exec\nINSERT INTO users (id, email) VALUES (@id, @email);\n",
    );

    let result = effql::generate(dir.path(), None, None).unwrap();
    assert_eq!(result.source, effql::SchemaSource::Migrations);
    assert_eq!(result.migration_count, 2);
    let output = std::fs::read_to_string(&result.out_file).unwrap();
    assert!(output.contains("  email: Schema.String,"), "{output}");
    assert!(
        output.contains("  bio: Schema.NullOr(Schema.String),"),
        "{output}"
    );
    assert!(
        output.contains("mood: Schema.NullOr(Schema.Literals([\"happy\", \"sad\"]))"),
        "{output}"
    );
    assert!(
        output.contains("  id: Schema.String.check(Schema.isGUID()),"),
        "{output}"
    );

    // prepare works from PGlite too, and check agrees.
    effql::prepare(dir.path(), None, None).unwrap();
    assert!(matches!(
        effql::check(dir.path(), None, None).unwrap(),
        effql::CheckOutcome::UpToDate(_)
    ));
}

#[test]
fn reports_migration_errors_and_missing_extensions() {
    if !enabled() {
        return;
    }
    let dir = project(
        "",
        &[(
            "0001_init.sql",
            "CREATE TABLE users (id uuid PRIMARY KEY);\nSELECT * FROM nope;",
        )],
        "-- name: Q :many\nSELECT id FROM users;\n",
    );
    let error = format!(
        "{:#}",
        effql::generate(dir.path(), None, None).err().unwrap()
    );
    assert!(error.contains("0001_init.sql failed"), "{error}");
    assert!(error.contains("\"nope\" does not exist"), "{error}");

    let dir = project(
        "[shadow]\nextensions = [\"postgis\"]\n",
        &[("0001_init.sql", "CREATE EXTENSION postgis;")],
        "-- name: Q :one\nSELECT 1 AS one;\n",
    );
    let error = format!(
        "{:#}",
        effql::generate(dir.path(), None, None).err().unwrap()
    );
    assert!(
        error.contains("PGlite has no extension \"postgis\""),
        "{error}"
    );
}
