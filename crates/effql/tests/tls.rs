//! TLS against a real Postgres with `ssl = on`. Set EFFQL_TEST_TLS_DATABASE_URL
//! (a URL whose host is `localhost`, without sslmode) and EFFQL_TEST_TLS_CERTS
//! (the directory written by scripts/make-test-certs.sh) to run them.

use effql::db::connect;

struct Tls {
    url: String,
    certs: String,
}

fn tls() -> Option<Tls> {
    match (
        std::env::var("EFFQL_TEST_TLS_DATABASE_URL"),
        std::env::var("EFFQL_TEST_TLS_CERTS"),
    ) {
        (Ok(url), Ok(certs)) => Some(Tls { url, certs }),
        _ => {
            eprintln!(
                "skipped: set EFFQL_TEST_TLS_DATABASE_URL and EFFQL_TEST_TLS_CERTS to run TLS tests"
            );
            None
        }
    }
}

impl Tls {
    fn with(&self, params: &str) -> String {
        let separator = if self.url.contains('?') { '&' } else { '?' };
        format!("{}{separator}{params}", self.url)
    }

    fn with_host(&self, host: &str, params: &str) -> String {
        self.with(params).replacen("localhost", host, 1)
    }
}

fn encrypted(url: &str) -> bool {
    let mut client = connect(url).unwrap_or_else(|e| panic!("{url}: {e:#}"));
    client
        .query_one(
            "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
            &[],
        )
        .unwrap()
        .get(0)
}

#[test]
fn encrypts_with_require_and_prefer() {
    let Some(tls) = tls() else { return };
    assert!(encrypted(&tls.with("sslmode=require")));
    assert!(encrypted(&tls.with("sslmode=prefer")));
    assert!(encrypted(&tls.url));
    // `require` does not check the certificate, so a mismatched host is fine.
    assert!(encrypted(&tls.with_host("127.0.0.1", "sslmode=require")));
    assert!(!encrypted(&tls.with("sslmode=disable")));
}

#[test]
fn verifies_the_chain_and_host() {
    let Some(tls) = tls() else { return };
    let ca = format!("{}/ca.crt", tls.certs);
    let other = format!("{}/other-ca.crt", tls.certs);

    assert!(encrypted(
        &tls.with(&format!("sslmode=verify-full&sslrootcert={ca}"))
    ));
    // verify-ca checks the chain but not the host name.
    assert!(encrypted(&tls.with_host(
        "127.0.0.1",
        &format!("sslmode=verify-ca&sslrootcert={ca}")
    )));

    let wrong_host = connect(&tls.with_host(
        "127.0.0.1",
        &format!("sslmode=verify-full&sslrootcert={ca}"),
    ));
    assert!(
        wrong_host.is_err(),
        "verify-full accepted a certificate for another host"
    );

    let wrong_ca = connect(&tls.with(&format!("sslmode=verify-full&sslrootcert={other}")));
    assert!(wrong_ca.is_err(), "verify-full accepted an unknown CA");
    // libpq: `require` with a root certificate verifies the chain.
    let require_wrong_ca = connect(&tls.with(&format!("sslmode=require&sslrootcert={other}")));
    assert!(
        require_wrong_ca.is_err(),
        "require + sslrootcert accepted an unknown CA"
    );
}

#[test]
fn generates_over_tls() {
    let Some(tls) = tls() else { return };
    let dir = tempfile::tempdir().unwrap();
    let url = tls.with(&format!(
        "sslmode=verify-full&sslrootcert={}/ca.crt",
        tls.certs
    ));
    std::fs::write(
        dir.path().join("effql.toml"),
        format!("queries = [\"./q.sql\"]\nout_dir = \"./generated\"\n\n[db]\nurl = \"{url}\"\n"),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("q.sql"),
        "-- name: One :one\nSELECT 1 AS one;\n",
    )
    .unwrap();
    let result = effql::generate(dir.path(), None, None).unwrap();
    assert_eq!(result.query_count, 1);
}
