Remuda Lua runtime
==================

advice_list
-----------

``advice_list(path?) -> {{path, id, how, depth, owner}...}`` — Copies of the advice on one path or all, outermost first.

advice_member
-------------

``advice_member(path, id) -> boolean`` — Whether advice with this id is on a path.

advise
------

``advise(path, how, fn, opts) -> nil`` — Wrap the function at a `remuda.*` path. `how`: around\|before\|after\|override\|filter_args\|filter_return\|before_while\|before_until. `opts`: `id` (required; same id replaces), `depth` (-100 outermost).

after
-----

``after(seconds, fn) -> handle`` — Run a callback once after a delay without blocking the Lua image; cancel with handle:cancel().

attach
------

``attach(name) -> nil`` — Deprecated alias for `remuda.session.attach`.

buffer
------

``table`` — Namespace for creating and listing named text buffers.

buffers
-------

``table`` — The `remuda.buffer` registry table, keyed by buffer name.

caller
------

``caller() -> {kind: 'session'|'outside'|'unknown', session?: string, instance_id?: string}`` — ADVISORY only: peer ancestry identifies a managed session, outside, or unknown; outside does not prove operator identity. Same-UID Lua can run ``remuda -e`` and wrap ``_dispatch_extension_command``; Windows parent PIDs may be stale or chosen, so this is not an authentication boundary.

cancel
------

``cancel(handle) -> nil`` — Cancel a schedule by the handle `schedule()` returned.

capture
-------

``capture(name) -> string`` — Read a session's current screen as plain text.

capture_styled
--------------

``capture_styled(name) -> {rows, cursor = {row, col, visible}}`` — Read a session's screen as rows of {text, dim} spans, plus its cursor.

clear_hooks
-----------

``clear_hooks(opts) -> nil`` — Remove every hook registered under a group.

clear_input
-----------

``clear_input(name, key) -> {cleared = string|nil}`` — Write one trusted clear-line key to a session as an atomic input act. The core currently allows only exact Ctrl+U (byte 0x15), verified for Codex; use it only when the target agent's configured binding clears to the start of its input. Other keys are refused. Keys are limited to 1–16 bytes and four calls per session per second. Refuses during recent human typing or while a PTY writer is busy. Terminal screens do not generally identify composer contents, so `cleared` is nil when unknown ([Codex issue #20698](https://github.com/openai/codex/issues/20698)).

cli
---

``table`` — Declarative command-line parsing for extension handlers.

cli.capabilities
----------------

``cli.capabilities() -> {spec_versions, report_versions, features}`` — Report the spec versions, report versions and features this core supports; set report_version = 2 on a spec for the stable report envelope.

cli.parse
---------

``cli.parse(spec, argv) -> report`` — Parse a word list against a runtime command declaration without printing or exiting. Returns {ok, verb?, values, kind?, text, code}; set required = false on an optional positional (positionals are required by default), and set multiple = true on the final positional argument to collect message body words. A valued option can set required = true; a verb can set usage to an exact usage tail when its positional syntax has conditional forms.

cli.require
-----------

``cli.require(need) -> true | false, text`` — Check remuda.cli.capabilities() before sending a v2 spec: need = {features?, spec_version?, report_version?}. Returns true, or false and a diagnostic ending in 'Next: remuda upgrade'; a core without capabilities counts as old.

click
-----

``click(name, col, row, button?) -> nil`` — Send a mouse click at a terminal cell.

clock
-----

``clock() -> milliseconds`` — Monotonic milliseconds since this Lua image started.

close
-----

``close(name) -> nil`` — Deprecated alias for `remuda.session.close`.

cluster
-------

``table`` — Read-only discovery of this node's cluster membership. It reads the local registry only, never contacts a peer, and exposes no endpoint, key, credential or remote control response.

cluster.nodes
-------------

``cluster.nodes() -> { {id, alias, fingerprint, state, self}, ... } | nil, reason`` — List admitted cluster nodes as {id, alias, fingerprint, state, self} tables. id is the deterministic node id, fingerprint is the exact authentication identity for disambiguation, alias is optional display metadata, and self marks this node. Revoked nodes are omitted. Returns nil, 'no_cluster' before init, or nil, 'cluster_state_unreadable' when the local registry cannot be read; it never turns that failure into an empty list.

contribute
----------

``contribute(point, id, entry) -> nil`` — Fill an extension point: the same owner can replace its entry; another mod cannot. `entry.order` sorts (default 0).

contributions
-------------

``contributions(point) -> {{id, owner, entry}...}`` — A point's entries as {id, owner, entry} rows, entry a shallow copy, by entry.order then id.

daemon
------

``table`` — Facts about the daemon this Lua image runs in.

daemon.cached_metrics
---------------------

``daemon.cached_metrics() -> table | nil`` — Read the local background resource sample without running a command or probing the filesystem. Includes age_ms, CPU percent and memory/disk bytes when known.

daemon.reloaded_from
--------------------

``daemon.reloaded_from() -> pid | nil`` — The pid of the daemon this one took over from in a `remuda reload`, or nil when it started fresh. That daemon may still be finishing its last requests for up to 10 s. A core without it lacks the field, so test remuda.daemon.reloaded_from first.

daemon.socket_publication
-------------------------

``daemon.socket_publication() -> {state, reason?}`` — How this daemon published its socket. Returns {state = 'staged'} or {state = 'legacy', reason = text} (it fell back, or the operator set REMUDA_SOCKET_PUBLICATION=legacy). The same answer as the SocketPublication request; a core without remuda.daemon does not have it, so test remuda.daemon first.

db
--

``table`` — SQLite databases owned by mods. Each mod has its own namespace of databases, private to this user and daemon.

db.capabilities
---------------

``db.capabilities() -> table`` — Report optional remuda.db.open features. A core without this function predates the capability query, so do not assume must_exist is honored.

db.open
-------

``db.open(name [, opts]) -> db | nil, reason`` — Open (creating if needed, unless opts.must_exist is true) database NAME in the running mod's namespace: <state>/remuda/db/MOD/NAME.db. NAME is a plain identifier. opts may set max_bytes (default 64 MiB, at most 1 GiB), timeout_ms per statement (default 1000, at most 10000), busy_timeout_ms per lock wait (default and maximum 5000), and max_rows per query (default 10000, at most 100000). opts.migrations = true applies the mod's migrations/NAME/NNNN_x.up.sql steps (or pass an array of {name, up, down}); opts.must_exist = true refuses a missing database instead of creating it; see docs/lua.md. The handle has query(sql, params) -> rows, exec(sql, params) -> changes, batch(sql) -> true, limits() and close(); params is an array of nil, boolean, number or string. On current Core versions query_async(sql, params) and transaction_async({{sql=...,params=...}}) return a ticket: poll() returns done, result, reason; cancel() requests cancellation before commit. Pending work uses separate SQLite connections, with bounded workers, transaction size and query results. Failures return nil and a reason starting with no_mod, io, sql, busy, too_large, timeout, too_many_rows, denied (ATTACH, DETACH and most PRAGMAs), migration, too_new, drift, foreign_key or closed. Outside a mod's own code it returns nil, 'no_mod: ...'.

define_key
----------

``define_key(spec) -> nil`` — Declare a contextual UI key, native action and generated help.

emit
----

``emit(event, ...) -> nil`` — Fire an event, running every hook registered for it.

emit_filter
-----------

``emit_filter(event, value, ...) -> value`` — Thread a value through each hook as `hook(value, ...)`; nil or an error leaves it unchanged.

emit_until_failure
------------------

``emit_until_failure(event, ...) -> boolean`` — Fire an event until a hook returns false (a veto). An erroring hook is no answer, never a veto.

emit_until_success
------------------

``emit_until_success(event, ...) -> value?`` — Fire an event until a hook returns non-nil, and return that value. An erroring hook is no answer.

event_counts
------------

``event_counts() -> {[event]=n}`` — How many times each event has been emitted.

every
-----

``every(seconds, fn) -> handle`` — Run a callback periodically without blocking the Lua image; cancel with handle:cancel(). If a callback finishes late, the next tick comes one interval after it ends, so the phase shifts and ticks do not burst to catch up.

exec
----

``exec(name) -> nil`` — Run an installed mod's entry source, by name, in this same image.

expect
------

``expect(session, branches, options?) -> handle`` — Watch a session asynchronously. Branches match a Lua pattern or predicate and run a key list or callback; `continue` keeps watching. Options accept a bounded timeout and unknown-screen matcher/callback.

expect_option
-------------

``expect_option(screen, label_predicate) -> number|nil`` — Pick a unique numbered menu option by its label.

extension_command
-----------------

``extension_command(name, handler(args, caller)) -> nil`` — Register a handler for an installed mod command. Its caller table includes advisory daemon-derived kind, session and instance_id fields, plus forwarded env/stdin values; kind outside does not establish operator identity.

fail
----

``fail(message, code?) -> never (default code 1; valid codes are 1..255)`` — Raise a deliberate CLI failure with a message and exit code.

feed
----

``feed(name, steps) -> nil`` — Deliver a sequence of bursts and pauses as one indivisible act.

fs
--

``table`` — Atomic replacement of files for trusted Lua callers.

fs.is_symlink
-------------

``fs.is_symlink(path) -> true | false | nil, reason`` — Whether the path itself is a link, without following it: true for a symlink, a dangling one included, and on Windows for a junction too (any reparse point that names another path); false for a plain file or directory. Only the last component is asked about: a link in a parent directory is followed. Returns nil and a reason: 'not_found', or one starting with 'denied: ' or 'unavailable: '. An empty or non-string path raises a Lua error.

fs.lock
-------

``fs.lock(path) -> handle | nil, 'held', info | nil, error`` — Take an exclusive, non-blocking OS advisory lock on the file at an absolute path the caller chooses; it is held until handle:release() or until this daemon exits, and the same path returns the same handle. The lock file is created owner-only, stays empty and is not opened through a symlink. The owner's line (session, pid, since) is kept in PATH.info and returned as info when another process holds the lock: it is message text only, never decide on it. Any other failure returns nil, error. It guards against accidents, such as a second daemon of the same user; it is not a security boundary: a hostile process of that user can delete the lock file while it is held, and a second owner can then lock a new file there.

fs.mkdir_new
------------

``fs.mkdir_new(path) -> true | nil, 'exists' | nil, error`` — Create one new directory without creating parents or trusting an existing path.

fs.read_regular_async
---------------------

``fs.read_regular_async(path, max_bytes) -> ticket | nil, reason`` — Start a bounded read of an absolute regular file without following a final symlink. Returns a ticket whose poll() returns done, bytes, reason. The file is opened on a worker.

fs.realpath
-----------

``fs.realpath(path) -> path | nil, reason`` — Resolve a path to the absolute path of what it names, following every symlink and removing '.' and '..'; the file or directory must exist. Pass an absolute path: a relative one is resolved against the daemon's working directory. On Windows the answer is a verbatim path: a prefix of two backslashes, a question mark and one backslash, then the drive (C:) or, for a network path, UNC and the server and share; a junction is followed like a symlink. Returns nil and a reason: 'not_found' (nothing there, or a link whose target is gone), or one starting with 'denied: ' or 'unavailable: '. An empty or non-string path raises a Lua error. The answer is true when it is made: a link changed afterwards is not seen.

fs.write_atomic
---------------

``fs.write_atomic(path, bytes, options?) -> true, nil | nil, error`` — Write bytes through a same-directory temporary file and atomically replace the target; private mode makes the file owner-only (mode 0600 on Unix, owner-only ACL on Windows).

hook_list
---------

``hook_list(event?) -> {{event, group, id, depth, owner, src, errors, last_error}...}`` — Copies of the registered hooks, for one event or all, in run order.

hooks
-----

``table`` — Deprecated for reading: use `hook_list`. The `remuda.on` table, keyed by event name; it becomes read-only once no mod edits it by hand.

hostname
--------

``hostname() -> string, nil | nil, error`` — The OS host name, read from the OS itself (not the environment). Returned unchanged and not sanitized for use in identifiers; callers slug it. Returns nil, error if the OS call fails or the name is empty, not UTF-8, or holds a control, line-separator (U+2028, U+2029) or bidi-control (U+061C, U+200E, U+200F, U+202A-U+202E, U+2066-U+2069) character.

http
----

``http.request(options) -> {cancel()}`` — Start an asynchronous bounded HTTP request; completion is delivered on the Lua image queue. pin_only must be a boolean; when true on http.request or http.peer_certificate, it replaces chain validation while preserving hostname, validity-date, and TLS signature checks. A valid SPKI pin and HTTPS are required; plain pin remains additive, and ca_file does not contribute chain trust in pin-only mode.

input
-----

``table`` — Terminal input words for text delivery and submission.

input.submit
------------

``input.submit(session, expect) -> status`` — Submit visible composer text; returns 'submitted' or 'unverified'.

input.text
----------

``input.text(session, text) -> nil`` — Deliver text as one burst, using bracketed paste when enabled by the child.

input.type_text
---------------

``input.type_text(session, text, settle?) -> status`` — Type text, honor the settle pause, then return 'submitted', 'unverified' or 'late'. 'late': the text is still being written to a slow pane and its Return follows when it lands (dropped after 30 s); do not resend, check the pane.

input_line_empty
----------------

``input_line_empty(session, opts?) -> true | nil, reason`` — true means only that the cursor row matches the empty-prompt shape; callers must add per-kind checks. Return true only when the cursor is immediately after a recognized prompt glyph (or one optional space) and its contiguous composer block above contains no non-blank rows; a blank row ends the block, and a Claude top frame border ends its frame. Other ambiguous screens return nil and a reason. Dim ghost spans are dropped before cursor-column math; dim ghost text is ignored, and visible paste placeholders count as content. Claude frame bars must start in column one; an indented frame returns nil. The exact Codex placeholder counts as empty for codex or generic mode. Pass opts.kind = 'shell', 'claude', or 'codex' for that policy; kind is optional, but agent-specific layouts can be ambiguous without it. Limit: a continuation prompt after a blank row inside the composer can still read as empty; rows below the cursor are not inspected (including '? for shortcuts' for every kind), and the Codex placeholder counts as empty regardless of rows below. Use stricter agent-specific recognizers in Butler Lua per kind. Unlike Butler's helper, this word requires a visible cursor, rejects unknown kinds, and recognizes only the built-in Codex placeholder.

insert
------

``insert(name, text) -> nil`` — Insert raw bytes into a session with nothing appended.

json
----

``table`` — Bounded JSON conversion for Lua values and UTF-8 JSON text.

json.array
----------

``json.array(table) -> table`` — Tag a dense Lua table as a JSON array, including an empty table.

json.decode
-----------

``json.decode(text) -> value, nil | nil, error`` — Decode strict UTF-8 JSON; repeated object keys and over-limit input return nil, error.

json.encode
-----------

``json.encode(value, options?) -> string`` — Encode a Lua value as bounded JSON; unsupported values raise a clear error.

json.null
---------

``value`` — The sentinel that represents JSON null in Lua tables.

json.object
-----------

``json.object(table) -> table`` — Tag a string-keyed Lua table as a JSON object, including an empty table.

key
---

``key(name, spec) -> nil`` — Press a named key, in Emacs kbd notation.

keymap_snapshot
---------------

``keymap_snapshot() -> table`` — Effective UI bindings and startup readiness; refresh by reopening the UI.

kill
----

``kill(id) -> nil`` — Terminate a process started with `remuda.process`, by id.

list_dir
--------

``list_dir(dir) -> {string...}`` — List a directory's entries.

ls
--

``ls() -> {session...}`` — Deprecated alias for `remuda.session.list`.

mkdir
-----

``mkdir(dir) -> nil`` — Create a directory, including its parents.

new
---

``new(name?, argv?, cwd?, env?, options?) -> name, instance_id`` — Deprecated alias for `remuda.session.new`; returns name and registered instance_id.

on
--

``on(event, fn, opts?) -> nil`` — Register a callback to run when an event fires. `opts`: `group`, `id` (same group+id replaces), `depth` (-100..100, lower first).

pending
-------

``pending({timeout?, on_cancel?}) -> handle`` — Return a bounded handle for an extension command's deferred result, including secret and visible line prompts.

process
-------

``process{argv, on_line?, on_exit?(code, id), cwd?, env?, clear_env?} -> id; process.run(spec) -> {code, stdout, stderr, timed_out}`` — Spawn an asynchronous plain-pipe child; process.run executes argv synchronously with bounded timeout and output. `env`, when given, sets string variables on top of the daemon's environment. `clear_env=true` starts with an empty environment before applying `env`; callers must pass every variable the child needs, including SystemRoot and PATH on Windows. Names cannot be empty or contain '=' or NUL; names and values must be strings, and values cannot contain NUL. On Windows, environment names are case-insensitive: names differing only by case refer to the same variable, and which value wins is undefined; do not pass both. `cwd`, when given, is an absolute path to an existing directory where the child starts. With `cwd`, a bare argv[1] is searched in the daemon's absolute PATH entries; without `cwd`, lookup uses the child's PATH. With `cwd`, `argv[1]` must be an absolute path or a bare command name, and a bare name is never searched in `cwd`. Use this word, not process.run, for a command that can take longer than 30 seconds.

process.run
-----------

``process.run{argv, stdin?, timeout?, cwd?, stdin_hold_until_lines?, env?, clear_env?} -> {code, stdout, stderr, timed_out, signal?}`` — Run argv directly without a shell; inherits the daemon's environment unless `clear_env=true`, then applies `env` string variables. Callers using a cleared environment must pass every variable the child needs, including SystemRoot and PATH on Windows. Names cannot be empty or contain '=' or NUL; names and values must be strings, and values cannot contain NUL. On Windows, environment names are case-insensitive: names differing only by case refer to the same variable, and which value wins is undefined; do not pass both. Unless `cwd` is given, the child inherits the daemon's working directory. `cwd` is an absolute path to an existing directory where the child starts. With `cwd`, a bare argv[1] is searched in the daemon's absolute PATH entries; without `cwd`, lookup uses the child's PATH. With `cwd`, `argv[1]` must be an absolute path or a bare command name, and a bare name is never searched in `cwd`. Blocks the Lua image until exit or timeout (default 5s, max 30s; longer commands use remuda.process), captures each stream up to 1 MiB. `stdin_hold_until_lines`, when set to an integer from 1 through 1000, keeps stdin open until stdout has that many newlines, the child exits, or timeout. Surviving descendants can keep pipes open; at most 16 background output readers are allowed.

processes
---------

``processes() -> {id...}`` — List the ids of every process started with `remuda.process` that is still running.

random_bytes
------------

``random_bytes(n) -> string`` — Return n binary-safe bytes from the OS CSPRNG. n must be a whole number from 1 through 65536; integer-valued Lua floats such as 32.0 are accepted. Raises a Lua error if the OS source fails.

rebind
------

``rebind(context, action, key) -> nil`` — Atomically replace an action's key in its context.

reload
------

``reload(name) -> nil`` — Reload a lifecycle-managed mod in this image, preserving state and replacing its registrations.

remove_dir_all
--------------

``remove_dir_all(dir) -> nil`` — Remove a directory and everything under it.

request_counts
--------------

``request_counts() -> string`` — The daemon's own request-dispatch counts (list/eval/capture_styled), counted at the one place every round trip crosses. Use it to measure how many round trips a real operation actually costs.

schedule
--------

``schedule(spec) -> handle`` — Register a periodic callback, run every `every` seconds; optional `after` sets the first firing delay from creation. Without it, the first firing depends on daemon uptime.

schedule_fires
--------------

``schedule_fires() -> {[name]=n}`` — How many times each named schedule has fired.

schedule_skips
--------------

``schedule_skips() -> string`` — How many periodic-schedule ticks the daemon has skipped because the previous tick's callback was still running, and how many of those skips are still consecutive right now.

schedules
---------

``table`` — The `remuda.schedule` registry table, keyed by the handle `schedule()` returned.

send
----

``send(name, text) -> nil`` — Deliver a line of text to a session, with Enter appended.

session
-------

``session(name) -> handle; table {list, new, close, attach, resize, remote_input, team}`` — Calling remuda.session(name) returns a handle onto that named session; the namespace also provides list, new, close, attach, resize, remote_input and team.

session.attach
--------------

``session.attach(name) -> nil`` — Enter raw mode on a session.

session.close
-------------

``session.close(name) -> nil`` — End a session, live or already self-exited.

session.list
------------

``session.list() -> {session...}`` — List every session in the registry, reaping exited ones unless REMUDA_KEEP_EXITED is set.

session.new
-----------

``session.new(name?, argv?, cwd?, env?, options?) -> name, instance_id`` — Start a session and return its name and registered instance_id. remote_input_disabled is accepted for compatibility, but current builds do not enforce the per-session opt-out (see docs/cluster-security.md).

session.resize
--------------

``session.resize(name, cols, rows) -> true | nil, err`` — Resize a session's terminal (cols 20..1000, rows 24..500).

session.team
------------

``session.team(name, instance_id, team | nil) -> true | nil, err`` — Set optional advisory team metadata (agent_kind, model, leader, remote_leader, depth) for one exact live instance. A remote_leader supplies node_fingerprint, name and instance_id. Invalid metadata is refused as a whole and never grants authority.

storage
-------

``table`` — Namespace for resolving per-user config, data, state and cache directories.

storage.dir
-----------

``storage.dir(kind) -> path | nil, 'unavailable: reason'`` — Return the absolute user directory for config, data, state or cache. On Windows, an absolute ``XDG_*_HOME`` value takes precedence over Local AppData. Returns nil and an unavailable reason when the path cannot be resolved; unknown kinds raise a Lua usage error.

system
------

``table`` — OS services for trusted Lua callers.

system.credential.backend
-------------------------

``system.credential.backend() -> 'keychain' | 'wincred' | nil`` — The OS credential store in use: 'keychain' (the macOS login Keychain), 'wincred' (Windows Credential Manager), or nil where there is none, in which case put, get and delete return nil, 'unavailable: no credential store on this OS'.

system.credential.delete
------------------------

``system.credential.delete(name) -> true | nil, reason`` — Remove a stored secret. The reason is 'not_found' when nothing is stored under name, or starts with 'unavailable: ' or 'denied: '.

system.credential.get
---------------------

``system.credential.get(name) -> secret | nil, reason`` — Read a secret back, binary-safe. The reason is 'not_found' when nothing is stored under name, or starts with 'unavailable: ' or 'denied: '. On macOS the Keychain may ask the user to allow access; the call, and the whole Lua image with it, waits until the user answers.

system.credential.put
---------------------

``system.credential.put(name, secret) -> true | nil, reason`` — Store a secret in the OS credential store under service 'remuda' and account name, replacing any earlier value. name is 1 to 255 printable ASCII characters without spaces; secret is 1 to 2048 bytes; anything else raises a Lua error. Returns nil and a reason starting with 'unavailable: ' or 'denied: ' when the store cannot be used. The store is not a sandbox: any Lua code in this image, MCP run_script included, can read, replace or delete what is stored here.

tool
----

``tool(spec) -> word`` — Define a word and export it as an MCP tool.

tools
-----

``table`` — The `remuda.tool` registry table, keyed by tool name.

type_text
---------

``type_text(session, text, settle?) -> status`` — Type text into a session and submit it with Return; returns 'submitted', 'unverified' or 'late'. 'late': the text is still being written to a slow pane and its Return follows when it lands (dropped after 30 s); do not resend, check the pane.

unadvise
--------

``unadvise(path, id) -> nil`` — Remove the advice with this id from a path; the last one removed restores the original.

unbind
------

``unbind(context, key) -> nil`` — Remove an effective contextual UI binding.

vfs
---

``table`` — Access to the cluster file store at remuda:// URIs. Calls answer from this node's index and cached copies and never wait on the network; put and rm tell peers in the background. Failures return nil and a reason starting with a code: no_cluster, not_found, not_local, bad_uri, wrong_cluster, corrupt, too_large or io.

vfs.list
--------

``vfs.list(prefix_uri) -> {stat...} | nil, reason`` — List stored files whose path starts with the prefix in a remuda:// URI (remuda:/// lists everything), as stat tables sorted by path.

vfs.put
-------

``vfs.put(uri, bytes [, replicas]) -> stat | nil, reason`` — Store bytes at a remuda:// URI on this node and tell peers in the background, like `remuda drive put`. replicas defaults to the vfs setting. This and vfs.rm are the only ways Lua writes the store; the index database is never opened from Lua.

vfs.read
--------

``vfs.read(uri) -> bytes | nil, reason`` — Return the bytes of a stored file from this node's verified copy. Returns nil, 'not_local: ...' when this node has no copy yet.

vfs.rm
------

``vfs.rm(uri) -> true | nil, reason`` — Delete a stored file everywhere (a tombstone), like `remuda drive rm`, telling peers in the background.

vfs.stat
--------

``vfs.stat(uri) -> {path, version, sha256, size, mtime, replicas, writer, local, synced_at, conflicts} | nil, reason`` — Describe a stored file: path, version, sha256, size, mtime, replicas, writer, local (whether this node holds a copy), synced_at (unix time a peer index was last merged here, or nil) and conflicts (concurrent writes kept beside this one, each {version, writer, sha256, size, deleted, mtime}; the next put or rm settles them). A file known here without a local copy still returns its table, with local = false.

wait_for
--------

``wait_for(session, pattern, seconds?) -> string`` — Wait until a session's screen matches a Lua pattern, then answer with that screen. Fails when the deadline passes instead of answering with a screen that does not match. Use it after `send` rather than guessing a delay.

window
------

``table`` — Namespace for the current screen window.

windows
-------

``table`` — The `remuda.window` registry table, keyed by window id.
