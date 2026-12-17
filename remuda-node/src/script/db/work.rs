//! Bounded SQLite work with a worker-owned connection to the same mod database.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

const MAX_READS: usize = 3;
const MAX_WRITES: usize = 1;
const MAX_STATEMENTS: usize = 128;
const MAX_PARAMS: usize = 128;
const MAX_BYTES: usize = 2 * 1024 * 1024;
const WORK_BUDGET: Duration = Duration::from_secs(1);
static READS: AtomicUsize = AtomicUsize::new(0);
static WRITES: AtomicUsize = AtomicUsize::new(0);

struct Slot(&'static AtomicUsize);

impl Slot {
    fn take(operation: &Operation) -> Option<Self> {
        let (counter, limit) = match operation {
            Operation::Query(_) => (&READS, MAX_READS),
            Operation::Transaction(_) => (&WRITES, MAX_WRITES),
        };
        counter
            .try_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active < limit).then_some(active + 1)
            })
            .ok()
            .map(|_| Self(counter))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

struct Statement {
    sql: String,
    params: Vec<SqlValue>,
}

impl Statement {
    fn read(sql: String, params: Option<Table>, bytes: &mut usize) -> mlua::Result<Self> {
        if params
            .as_ref()
            .is_some_and(|table| table.raw_len() > MAX_PARAMS)
        {
            return Err(mlua::Error::runtime("too many asynchronous SQL parameters"));
        }
        let params = from_lua(params)?;
        let size = sql.len()
            + params
                .iter()
                .map(|value| match value {
                    SqlValue::Text(text) => text.len(),
                    SqlValue::Blob(bytes) => bytes.len(),
                    _ => 8,
                })
                .sum::<usize>();
        *bytes = bytes.checked_sub(size).ok_or_else(|| {
            mlua::Error::runtime("asynchronous SQLite request exceeds its byte limit")
        })?;
        Ok(Self { sql, params })
    }
}

enum Operation {
    Query(Statement),
    Transaction(Vec<Statement>),
}

enum Output {
    Rows(QueryRows),
    Changes(Vec<usize>),
}

fn authorize_worker(context: AuthContext<'_>) -> Authorization {
    match context.action {
        AuthAction::Transaction { .. } | AuthAction::Savepoint { .. } => Authorization::Deny,
        _ => authorize(context),
    }
}

fn run(
    location: &Path,
    limits: Limits,
    operation: Operation,
    cancelled: &AtomicBool,
) -> Result<Output, String> {
    if cancelled.load(Ordering::Acquire) {
        return Err("not_dispatched: SQLite work was cancelled".into());
    }
    let deadline = Instant::now() + WORK_BUDGET;
    let dir = location.parent().expect("mod database directory");
    let name = location
        .file_name()
        .and_then(|name| name.to_str())
        .expect("validated database name");
    let busy = Duration::from_millis(limits.busy_timeout_ms).min(WORK_BUDGET);
    let mut conn = crate::platform::sqlite::open_with_busy_timeout(dir, name, false, busy)
        .map_err(|error| format!("io: {error}"))?;
    let statement_deadline = install_statement_deadline(&mut conn)?;
    let timeout = Duration::from_millis(limits.timeout_ms);
    *statement_deadline.lock().unwrap() = Some(deadline.min(Instant::now() + timeout));
    if cancelled.load(Ordering::Acquire) || Instant::now() >= deadline {
        return Err("not_dispatched: SQLite work expired before execution".into());
    }
    match operation {
        Operation::Query(statement) => {
            conn.pragma_update(None, "query_only", true)
                .map_err(reason)?;
            conn.authorizer(Some(authorize_worker)).map_err(reason)?;
            query_rows(
                &conn,
                &statement.sql,
                statement.params,
                limits.max_rows,
                Some(MAX_BYTES),
            )
            .map(Output::Rows)
        }
        Operation::Transaction(statements) => {
            configure_page_limit(&conn, limits.max_bytes)?;
            conn.execute_batch("BEGIN IMMEDIATE").map_err(reason)?;
            conn.authorizer(Some(authorize_worker)).map_err(reason)?;
            let changes = statements
                .into_iter()
                .map(|statement| {
                    if cancelled.load(Ordering::Acquire) || Instant::now() >= deadline {
                        return Err("timeout: SQLite transaction did not commit".into());
                    }
                    *statement_deadline.lock().unwrap() =
                        Some(deadline.min(Instant::now() + timeout));
                    conn.execute(&statement.sql, rusqlite::params_from_iter(statement.params))
                        .map_err(reason)
                })
                .collect::<Result<Vec<_>, _>>();
            conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
                .map_err(reason)?;
            match changes {
                Ok(changes) if !cancelled.load(Ordering::Acquire) && Instant::now() < deadline => {
                    conn.execute_batch("COMMIT")
                        .map_err(|error| format!("uncertain: SQLite commit: {error}"))?;
                    Ok(Output::Changes(changes))
                }
                other => {
                    conn.execute_batch("ROLLBACK")
                        .map_err(|error| format!("uncertain: SQLite rollback: {error}"))?;
                    Err(other
                        .err()
                        .unwrap_or_else(|| "timeout: SQLite transaction did not commit".into()))
                }
            }
        }
    }
}

struct Ticket {
    result: Receiver<Result<Output, String>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl UserData for Ticket {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("cancel", |_, this, ()| {
            this.cancelled.store(true, Ordering::Release);
            Ok(())
        });
        methods.add_method(
            "poll",
            |lua, this, ()| -> mlua::Result<(bool, Value, Option<String>)> {
                let result = match this.result.try_recv() {
                    Ok(result) => result,
                    Err(TryRecvError::Empty) => return Ok((false, Value::Nil, None)),
                    Err(TryRecvError::Disconnected) => {
                        return Ok((
                            true,
                            Value::Nil,
                            Some("uncertain: no SQLite worker result".into()),
                        ));
                    }
                };
                match result {
                    Ok(Output::Rows(rows)) => {
                        Ok((true, Value::Table(rows_table(lua, rows)?), None))
                    }
                    Ok(Output::Changes(changes)) => {
                        Ok((true, Value::Table(lua.create_sequence_from(changes)?), None))
                    }
                    Err(error) => Ok((true, Value::Nil, Some(error))),
                }
            },
        );
    }
}

fn start(lua: &Lua, db: &Db, operation: Operation) -> mlua::Result<(Value, Option<String>)> {
    if db.conn.borrow().is_none() {
        return Ok((
            Value::Nil,
            Some("closed: this database handle was closed".into()),
        ));
    }
    let Some(slot) = Slot::take(&operation) else {
        return Ok((
            Value::Nil,
            Some("not_dispatched: SQLite workers are busy".into()),
        ));
    };
    let (sender, result) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = cancelled.clone();
    let location = db.location.clone();
    let limits = db.limits;
    let worker = std::thread::Builder::new()
        .name("remuda-sqlite".into())
        .spawn(move || {
            let _slot = slot;
            let result = run(&location, limits, operation, &worker_cancelled).map_err(|error| {
                if error == "interrupted" {
                    "timeout: SQLite statement ran too long".into()
                } else {
                    error
                }
            });
            let _ = sender.send(result);
        });
    if let Err(error) = worker {
        return Ok((
            Value::Nil,
            Some(format!("not_dispatched: SQLite worker: {error}")),
        ));
    }
    Ok((
        Value::UserData(lua.create_userdata(Ticket { result, cancelled })?),
        None,
    ))
}

pub(super) fn add_methods<M: UserDataMethods<Db>>(methods: &mut M) {
    methods.add_method(
        "query_async",
        |lua, db, (sql, params): (String, Option<Table>)| {
            let mut bytes = MAX_BYTES;
            let statement = Statement::read(sql, params, &mut bytes)?;
            start(lua, db, Operation::Query(statement))
        },
    );
    methods.add_method("transaction_async", |lua, db, commands: Table| {
        let count = commands.raw_len();
        if !(1..=MAX_STATEMENTS).contains(&count) {
            return Err(mlua::Error::runtime(
                "expected 1 to 128 SQLite transaction statements",
            ));
        }
        let mut bytes = MAX_BYTES;
        let statements = (1..=count)
            .map(|index| {
                let item = commands.raw_get::<Table>(index)?;
                Statement::read(item.raw_get("sql")?, item.raw_get("params")?, &mut bytes)
            })
            .collect::<mlua::Result<_>>()?;
        start(lua, db, Operation::Transaction(statements))
    });
}
