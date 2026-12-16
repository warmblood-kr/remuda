# Lua checks

Run these commands from the repository root. Tested with Luacheck 1.2.0
and ast-grep 0.51.4. Both are development tools.

```sh
luacheck remuda-node/src remuda-node/tests remuda-browser/gui
ast-grep test -c tools/lua-lint/sgconfig.yml --skip-snapshot-tests
ast-grep scan -c tools/lua-lint/sgconfig.yml remuda-node/src remuda-browser/gui
```

The rule reports one warning per `if` with at least two direct `elseif`
branches. A dispatch table can help when every branch compares the same
event key. Keep priority explicit when conditions overlap. Test programs
often simulate many events in a single script. To review them too, add
`remuda-node/tests` to the scan paths.

Luacheck uses the Lua 5.4 standard library and the globals that each host
provides. Keep new globals scoped to the file or fixture that needs them.
For an additional complexity report, run the following command. Boolean
operators count toward complexity, even in table initializers.

```sh
luacheck --max-cyclomatic-complexity 10 remuda-node/src remuda-browser/gui
```

Put substantial Lua programs in `.lua` files and embed them with
`include_str!` or `include_bytes!`. These tools do not parse Rust literals.
Keep short expressions or fragments that depend on Rust formatting next
to the caller.
