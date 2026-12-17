use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "remuda-dblua-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A Lua state with `open(owner, name, opts)` bound to a scratch root.
fn lua_at(root: &Path) -> Lua {
    let lua = Lua::new();
    let root = root.to_path_buf();
    let open = lua
        .create_function(
            move |lua, (owner, name, opts): (String, String, Option<Table>)| {
                let limits = limits_from(opts.as_ref())?;
                let migrations = migrations_from(opts.as_ref())?;
                let must_exist = must_exist_from(opts.as_ref())?;
                open_answer(lua, &root, &owner, &name, limits, migrations, must_exist)
            },
        )
        .unwrap();
    lua.globals().set("open", open).unwrap();
    lua
}

fn run(lua: &Lua, code: &str) -> String {
    lua.load(code).eval::<String>().unwrap()
}

#[test]
fn values_round_trip_and_null_is_nil() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    let got = run(
        &lua,
        r#"
        local db = assert(open("butler", "notes"))
        assert(db:batch("CREATE TABLE t (a, b, c, d, e, f)"))
        assert(db:exec("INSERT INTO t VALUES (?, ?, ?, ?, ?, ?)", {nil, true, 42, 1.5, "hi", "\0\255"}) == 1)
        local rows = assert(db:query("SELECT * FROM t WHERE c = ?", {42}))
        local r = rows[1]
        return table.concat({#rows, tostring(r.a), r.b, math.type(r.c), r.d, r.e, #r.f}, ",")
    "#,
    );
    assert_eq!(got, "1,nil,1,integer,1.5,hi,2");
}

#[test]
fn each_mod_gets_its_own_directory_and_files() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    run(
        &lua,
        r#"
        assert(assert(open("butler", "notes")):batch("CREATE TABLE b (x)"))
        assert(assert(open("other-mod", "notes")):batch("CREATE TABLE o (x)"))
        local rows = assert(assert(open("butler", "notes")):query("SELECT name FROM sqlite_master"))
        assert(#rows == 1 and rows[1].name == "b", "a mod saw another mod's table")
        return ""
    "#,
    );
    assert!(scratch.0.join("butler/notes.db").is_file());
    assert!(scratch.0.join("other-mod/notes.db").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&scratch.0.join("butler")), 0o700);
        for file in crate::platform::sqlite::files(&scratch.0.join("butler/notes.db")) {
            assert_eq!(mode(&file), 0o600, "{}", file.display());
        }
    }
}

#[test]
fn a_name_that_is_not_a_plain_identifier_raises() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    for (owner, name) in [
        ("butler", "../x"),
        ("butler", "a/b"),
        ("butler", ""),
        ("butler", "notes.db"),
        ("../up", "x"),
        ("a/b", "x"),
    ] {
        let code = format!("return open({owner:?}, {name:?})");
        assert!(
            lua.load(&code).exec().is_err(),
            "{owner}/{name} was accepted"
        );
    }
    assert!(!scratch.0.exists() || std::fs::read_dir(&scratch.0).unwrap().next().is_none());
}

#[test]
fn a_write_past_max_bytes_fails_too_large() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    let got = run(
        &lua,
        r#"
        local db = assert(open("m", "big", {max_bytes = 65536}))
        assert(db:batch("CREATE TABLE t (b)"))
        for _ = 1, 100 do
          local ok, err = db:exec("INSERT INTO t VALUES (randomblob(4096))")
          if not ok then return err end
        end
        return "no limit"
    "#,
    );
    assert!(got.starts_with("too_large: "), "{got}");
}

#[test]
fn a_statement_past_timeout_ms_fails_timeout() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    let started = Instant::now();
    let got = run(
        &lua,
        r#"
        local db = assert(open("m", "slow", {timeout_ms = 50}))
        local _, err = db:query("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT count(*) AS c FROM n")
        local ok = db:query("SELECT 1 AS one")
        return tostring(err) .. "|" .. tostring(ok ~= nil)
    "#,
    );
    assert!(got.starts_with("timeout: "), "{got}");
    assert!(got.ends_with("|true"), "the handle stayed broken: {got}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_query_past_max_rows_fails_too_many_rows() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    let got = run(
        &lua,
        r#"
        local db = assert(open("m", "rows", {max_rows = 5}))
        assert(#assert(db:query("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5) SELECT i FROM n")) == 5)
        local _, err = db:query("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 6) SELECT i FROM n")
        return err
    "#,
    );
    assert!(got.starts_with("too_many_rows: "), "{got}");
}

#[test]
fn a_handle_cannot_reach_other_files_or_undo_its_limits() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    let other = scratch.0.join("victim.db");
    lua.globals()
        .set("victim", other.display().to_string())
        .unwrap();
    let code = r#"
        local db = assert(open("m", "reach"))
        local out = {}
        for _, sql in ipairs({
          "ATTACH DATABASE '" .. victim .. "' AS v",
          "VACUUM INTO '" .. victim .. "'",
          "PRAGMA journal_mode = DELETE",
          "PRAGMA max_page_count = 999999999",
          "PRAGMA writable_schema = ON",
          "PRAGMA user_version = 3",
        }) do
          local ok, err = db:exec(sql)
          out[#out + 1] = ok and ("allowed " .. sql) or err:match("^(%a+):")
        end
        out[#out + 1] = db:query("PRAGMA user_version")[1].user_version
        return table.concat(out, ",")
    "#;
    let got = run(&lua, code);
    assert_eq!(got, "denied,denied,denied,denied,denied,denied,0");
    assert!(!other.exists(), "a handle wrote {}", other.display());
}

#[test]
fn a_closed_handle_answers_closed_and_limits_have_ceilings() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    let got = run(
        &lua,
        r#"
        local db = assert(open("m", "c"))
        local limits = db:limits()
        db:close()
        local _, err = db:query("SELECT 1")
        return err .. "|" .. limits.max_bytes .. "|" .. limits.timeout_ms .. "|" .. limits.max_rows
    "#,
    );
    assert_eq!(
        got,
        "closed: this database handle was closed|67108864|1000|10000"
    );
    assert!(lua
        .load(r#"open("m", "c", {timeout_ms = 999999})"#)
        .exec()
        .is_err());
    assert!(lua
        .load(r#"open("m", "c", {max_rows = 0})"#)
        .exec()
        .is_err());
}

const STEPS: &str = r#"
    local steps = {
      { name = "create", up = "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT);",
        down = "DROP TABLE notes;" },
      { name = "tags", up = "ALTER TABLE notes ADD COLUMN tag TEXT;",
        down = "ALTER TABLE notes DROP COLUMN tag;" },
    }
"#;

#[test]
fn open_applies_migrations_and_a_newer_database_refuses_older_code() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    let got = run(
        &lua,
        &format!(
            r#"{STEPS}
        local db = assert(open("butler", "notes", {{ migrations = steps }}))
        assert(db:exec("INSERT INTO notes (body, tag) VALUES ('a', 't')") == 1)
        local version = db:query("PRAGMA user_version")[1].user_version
        db:close()
        local old, why_old = open("butler", "notes", {{ migrations = {{ steps[1] }} }})
        local none, why_none = open("butler", "notes")
        steps[1].up = steps[1].up .. " -- edited"
        local edited, why_edited = open("butler", "notes", {{ migrations = steps }})
        return table.concat({{version, tostring(old), why_old, tostring(none), why_none,
          tostring(edited), why_edited}}, "|")
    "#
        ),
    );
    let parts: Vec<&str> = got.split('|').collect();
    assert_eq!(parts[0], "2");
    assert_eq!(parts[1], "nil");
    assert!(
        parts[2].starts_with("too_new: notes.db is at version 2, this code knows 1"),
        "{got}"
    );
    assert!(parts[4].starts_with("too_new:"), "{got}");
    assert!(
        parts[6].starts_with("drift: notes.db step 1 (create)"),
        "{got}"
    );
}

#[test]
fn a_handle_cannot_write_the_version_or_the_migration_record() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    let got = run(
        &lua,
        &format!(
            r#"{STEPS}
        local db = assert(open("butler", "notes", {{ migrations = steps }}))
        local _, version = db:exec("PRAGMA user_version = 7")
        local _, record = db:exec("DELETE FROM _remuda_migrations")
        local _, drop = db:batch("DROP TABLE _remuda_migrations")
        local rows = assert(db:query("SELECT version, name FROM _remuda_migrations ORDER BY version"))
        return table.concat({{version, record, drop, #rows, rows[2].name}}, "|")
    "#
        ),
    );
    let parts: Vec<&str> = got.split('|').collect();
    assert!(
        parts[..3].iter().all(|part| part.starts_with("denied:")),
        "{got}"
    );
    assert_eq!(&parts[3..], ["2", "tags"]);
}

#[test]
fn a_failed_migration_returns_its_reason_and_changes_nothing() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    let got = run(
        &lua,
        r#"
        local bad = { { name = "attach", up = "ATTACH DATABASE 'x.db' AS x;" } }
        local db, why = open("butler", "notes", { migrations = bad })
        local again = assert(open("butler", "notes"))
        return tostring(db) .. "|" .. why .. "|" .. again:query("PRAGMA user_version")[1].user_version
    "#,
    );
    assert!(got.starts_with("nil|denied:"), "{got}");
    assert!(got.ends_with("|0"), "{got}");
}

#[test]
fn must_exist_refuses_a_missing_database_without_creating_it() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    let why = run(
        &lua,
        r#"
        local db, reason = open("butler", "missing", { must_exist = true })
        assert(db == nil, "must_exist opened a missing database")
        assert(reason:find("refusing to create", 1, true), reason)
        return reason
    "#,
    );
    assert!(why.contains("missing"), "{why}");
    assert!(!scratch.0.join("butler/missing.db").exists());
    assert!(!scratch.0.join("butler/missing.db-wal").exists());
    assert!(!scratch.0.join("butler/missing.db-shm").exists());
}

#[test]
fn the_default_still_creates_a_missing_database() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    run(
        &lua,
        r#"
        local db = assert(open("butler", "fresh"))
        return tostring(db ~= nil)
    "#,
    );
    assert!(scratch.0.join("butler/fresh.db").is_file());
}

#[test]
fn lua_database_lock_timeout_is_independent_of_statement_timeout() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    run(
        &lua,
        r#"
        db = assert(open("butler", "inbox", {busy_timeout_ms = 50, timeout_ms = 200}))
        assert(db:limits().busy_timeout_ms == 50)
        assert(db:exec("CREATE TABLE messages (value INTEGER)") == 0)
        return "ready"
        "#,
    );
    let dir = scratch.0.join("butler");
    let writer = crate::platform::sqlite::open_existing(&dir, "inbox.db").unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();

    let started = Instant::now();
    let answer = run(
        &lua,
        r#"
        local changed, err = db:exec("INSERT INTO messages VALUES (1)")
        assert(changed == nil)
        assert(#assert(db:query("SELECT value FROM messages")) == 0)
        return err
        "#,
    );
    assert!(answer.starts_with("busy:"), "{answer}");
    assert!(started.elapsed() < Duration::from_secs(2));

    writer.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        run(
            &lua,
            r#"return tostring(assert(db:exec("INSERT INTO messages VALUES (1)")))"#,
        ),
        "1"
    );
}

#[test]
fn async_read_remains_available_during_writer_contention_and_batches_rollback() {
    let scratch = Scratch::new();
    let lua = lua_at(&scratch.0);
    run(
        &lua,
        r#"
        db = assert(open("butler", "work", {busy_timeout_ms = 100}))
        assert(db:batch("CREATE TABLE messages (value INTEGER)"))
        assert(db:exec("INSERT INTO messages VALUES (1)") == 1)
        return "ready"
        "#,
    );
    let writer =
        crate::platform::sqlite::open_existing(&scratch.0.join("butler"), "work.db").unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    lua.load(
        r#"
        read = assert(db:query_async("SELECT value FROM messages"))
        write = assert(db:transaction_async({{sql="INSERT INTO messages VALUES (2)"}}))
        "#,
    )
    .exec()
    .unwrap();
    let wait = |name| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let result: (bool, Value, Option<String>) =
                lua.load(format!("return {name}:poll()")).eval().unwrap();
            if result.0 {
                break (result.1, result.2);
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let (rows, err) = wait("read");
    assert!(err.is_none(), "{err:?}");
    let first: Table = rows.as_table().unwrap().get(1).unwrap();
    assert_eq!(first.get::<i64>("value").unwrap(), 1);
    let (_, err) = wait("write");
    assert!(err.unwrap().starts_with("busy:"));
    writer.execute_batch("ROLLBACK").unwrap();

    lua.load(
        r#"
        batch = assert(db:transaction_async({
            {sql = "INSERT INTO messages VALUES (3)"},
            {sql = "COMMIT"},
        }))
        "#,
    )
    .exec()
    .unwrap();
    let (_, err) = wait("batch");
    assert!(err.unwrap().starts_with("denied:"));
    assert_eq!(
        run(
            &lua,
            r#"return tostring(#assert(db:query("SELECT value FROM messages")))"#
        ),
        "1"
    );
}
