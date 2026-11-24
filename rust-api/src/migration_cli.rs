//! Native replacement for the development database migration script.
use crate::{
    migrations,
    postgres::{self, usage::Config},
};
use std::{collections::BTreeMap, io::Read, path::PathBuf, time::Duration};

#[derive(Default)]
struct Options {
    dev: bool,
    prod: bool,
    create: bool,
    url: Option<String>,
    env_file: Option<PathBuf>,
    help: bool,
    json: bool,
    enable_rls: bool,
}
impl Options {
    fn parse(args: Vec<String>) -> Result<Self, String> {
        let mut options = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--help" | "-h" => options.help = true,
                "--json" if !options.json => options.json = true,
                "--enable-rls" if !options.enable_rls => options.enable_rls = true,
                "--dev" if !options.dev => options.dev = true,
                "--prod" if !options.prod => options.prod = true,
                "--create" if !options.create => options.create = true,
                "--url" if options.url.is_none() => {
                    options.url = Some(
                        args.next()
                            .filter(|s| !s.is_empty() && !s.starts_with("--"))
                            .ok_or("--url requires a value")?,
                    )
                }
                "--env-file" if options.env_file.is_none() => {
                    options.env_file = Some(PathBuf::from(
                        args.next()
                            .filter(|s| !s.is_empty() && !s.starts_with("--"))
                            .ok_or("--env-file requires a path")?,
                    ))
                }
                _ => return Err("unknown or duplicate option; use --help".into()),
            }
        }
        if options.dev && options.prod {
            return Err("--dev and --prod are mutually exclusive".into());
        }
        Ok(options)
    }
}
pub fn run(args: Vec<String>) -> Result<(), String> {
    let options = Options::parse(args)?;
    if options.help {
        println!(
            "Usage: codetether-migrate [--dev | --prod] [--create] [--url URL] [--env-file PATH] [--json] [--enable-rls]\n--enable-rls explicitly applies the legacy administrator RLS policy after migrations.\n--json emits applied/skipped migration names after success; failures use stderr and a nonzero exit.\nReads DATABASE_URL then A2A_DATABASE_URL; exported variables override .env values.\nDefault env file: .env in the current directory. --dev/--prod select a2a_server_dev/a2a_server only when the configured name matches either name.\nLocal PostgreSQL only (Unix socket or loopback TCP); no TLS. Does not require API authentication configuration."
        );
        return Ok(());
    }
    let explicit_url = options.url.is_some();
    let url = match options.url {
        Some(url) => url,
        None => database_url(options.env_file.as_ref())?,
    };
    let mut config = Config::from_url(&url, Duration::from_secs(60))
        .map_err(|_| "unsupported local PostgreSQL URL")?;
    if !explicit_url && options.dev && config.database == "a2a_server" {
        config.database = "a2a_server_dev".into();
    }
    if !explicit_url && options.prod && config.database == "a2a_server_dev" {
        config.database = "a2a_server".into();
    }
    if options.create {
        create_database(&config)?;
    }
    let database = postgres::migrations::Database::from_config(&config)
        .map_err(|_| "database connection failed")?;
    let report = migrations::run(database, &migrations::bundled())
        .map_err(|_| "database migration failed")?;
    if options.enable_rls {
        postgres::rls_admin::enable(&config).map_err(str::to_owned)?;
    }
    if options.json {
        use crate::json::{self, Object, Value};
        let names =
            |values: Vec<String>| Value::Array(values.into_iter().map(Value::String).collect());
        println!(
            "{}",
            json::encode(&Value::Object(Object::from([
                ("applied".into(), names(report.applied)),
                ("skipped".into(), names(report.skipped)),
                ("failed".into(), Value::Array(Vec::new())),
            ])))
        );
        return Ok(());
    }
    println!(
        "Migrations: {} applied, {} already applied.",
        report.applied.len(),
        report.skipped.len()
    );
    let mut connection = config
        .connect()
        .map_err(|_| "database verification connection failed")?;
    let tables = connection
        .query(
            "SELECT tablename FROM pg_tables WHERE schemaname='public' ORDER BY tablename",
            &[],
        )
        .map_err(|_| "table verification failed")?;
    println!("Tables ({}):", tables.rows.len());
    for row in tables.rows {
        if let Some(Some(name)) = row.first() {
            println!("  - {name:?}");
        }
    }
    Ok(())
}
pub fn create_database(config: &Config) -> Result<(), String> {
    let name = &config.database;
    if name.is_empty() || name.len() > 63 || name.chars().any(char::is_control) {
        return Err("invalid database name for creation".into());
    }
    let mut maintenance = config.clone();
    maintenance.database = "postgres".into();
    let mut connection = maintenance
        .connect()
        .map_err(|_| "database creation connection failed")?;
    let existing = connection
        .query("SELECT 1 FROM pg_database WHERE datname=$1", &[Some(name)])
        .map_err(|_| "database existence check failed")?;
    if !existing.rows.is_empty() {
        return Ok(());
    }
    let statement = format!("CREATE DATABASE \"{}\"", name.replace('"', "\"\""));
    match connection.query(&statement, &[]) {
        Ok(result)
            if result.command == "CREATE DATABASE"
                && result.transaction == postgres::Transaction::Idle =>
        {
            Ok(())
        }
        Err(postgres::Error::Server(code)) if &code == b"42P04" => Ok(()),
        _ => Err("database creation failed".into()),
    }
}
fn database_url(path: Option<&PathBuf>) -> Result<String, String> {
    let default = PathBuf::from(".env");
    let selected = path.unwrap_or(&default);
    let values = match std::fs::File::open(selected) {
        Ok(file) => {
            if !file
                .metadata()
                .map_err(|_| "env file metadata unavailable")?
                .is_file()
            {
                return Err("env path is not a file".into());
            }
            let mut content = String::new();
            file.take(1024 * 1024 + 1)
                .read_to_string(&mut content)
                .map_err(|_| "cannot read env file")?;
            if content.len() > 1024 * 1024 {
                return Err("env file too large".into());
            }
            dotenv(&content)?
        }
        Err(error) if path.is_none() && error.kind() == std::io::ErrorKind::NotFound => {
            BTreeMap::new()
        }
        Err(_) => return Err("cannot open env file".into()),
    };
    for key in ["DATABASE_URL", "A2A_DATABASE_URL"] {
        let value = match std::env::var(key) {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => values.get(key).cloned(),
            Err(_) => return Err("database environment value is not UTF-8".into()),
        };
        if let Some(value) = value.filter(|s| !s.is_empty()) {
            return Ok(value);
        }
    }
    Err("DATABASE_URL or A2A_DATABASE_URL is required".into())
}
fn dotenv(content: &str) -> Result<BTreeMap<String, String>, String> {
    let mut result = BTreeMap::new();
    for line in content.lines() {
        let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if !matches!(key, "DATABASE_URL" | "A2A_DATABASE_URL") {
            continue;
        }
        let value = value.trim();
        let value = if value.starts_with(['\'', '"']) {
            let quote = value.chars().next().unwrap();
            let end = value[1..]
                .find(quote)
                .ok_or("unterminated quoted database URL")?
                + 1;
            let trailing = value[end + 1..].trim();
            if !trailing.is_empty() && !trailing.starts_with('#') {
                return Err("invalid text after quoted database URL".into());
            }
            &value[1..end]
        } else {
            value.split_once(" #").map_or(value, |(v, _)| v).trim_end()
        };
        if value.contains("${") {
            return Err(
                "database URL interpolation is unsupported; export the resolved URL".into(),
            );
        }
        result.insert(key.into(), value.into());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_database_dotenv_without_evaluating_shell_text() {
        let rows=dotenv("export DATABASE_URL = 'postgresql://u:p@localhost/db' # note\nA2A_DATABASE_URL=postgresql://u:$(echo-secret)@localhost/other # comment\nIGNORED=anything").unwrap();
        assert_eq!(rows["DATABASE_URL"], "postgresql://u:p@localhost/db");
        assert!(rows["A2A_DATABASE_URL"].contains("$(echo-secret)"));
        assert!(!rows.contains_key("IGNORED"));
        assert!(dotenv("DATABASE_URL=\"unfinished").is_err());
        assert!(dotenv("DATABASE_URL=${SECRET}").is_err());
    }
    #[test]
    fn conflicting_or_incomplete_options_are_rejected_without_values() {
        for args in [
            vec!["--dev", "--prod"],
            vec!["--url"],
            vec!["--create", "--create"],
            vec!["--json", "--json"],
            vec!["--enable-rls", "--enable-rls"],
            vec!["private-sentinel"],
        ] {
            let error = Options::parse(args.into_iter().map(str::to_owned).collect())
                .err()
                .unwrap();
            assert!(!error.contains("private-sentinel"));
        }
    }
}
