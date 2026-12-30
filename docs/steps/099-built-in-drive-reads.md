# 099 — Built-in Drive reads and Browser delivery

## Before

CLI fetch could repair a missing or corrupt blob through a peer. Lua read was
local only. Browser evidence reads also supported repair with a deadline.
The experimental adapter read local blobs directly. Chat appended attachment
references to the end of the draft and allowed the body to be sent after an
upload failed. Drive rows carried optional size and omitted modification time.

## Desired outcome

Preserve each caller's read policy under one built-in provider. Make a failed
attachment visible until deliberately removed and put confirmed references
where an agent can see them in a long message. Let people find changed files
by size, name or modification time.

## Expected

- CLI keeps peer recovery and local-only behavior. Browser keeps its limits,
  digest check and repair deadline. Lua stays local. No root setting changes.
- A second implementation exercises scoped reads with synthetic identities.
  Revocation invalidates warm reads, pinned evidence never follows latest,
  and an outage never dispatches to the default provider.
- Multi-node attachment success requires a confirmed second copy. Reserve
  time for another candidate if the first stalls. A failed upload blocks
  sending until removed or confirmed. Keep a local receipt in the draft.
  Retry the original version without another upload. Confirmed links
  precede the message body.
- Show local time for a known winning revision. Sort loaded siblings with
  directories first. Preserve pagination cursors and mark partial views.

## Actual

Node Drive tests, private loopback cluster tests and Browser library tests,
in that order. The Browser fixture inspects the outgoing Inbox request.
Four tests require separate daemon or document fixtures.

```text
test result: ok. 248 passed; 0 failed; 0 ignored; 0 measured; 1938 filtered out; finished in 2.82s
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 21 filtered out; finished in 4.32s
test result: ok. 98 passed; 0 failed; 4 ignored; 0 measured; 154 filtered out; finished in 5.04s
```

The loopback test reproduced the metadata-only case from PR #1161. The
draft retained its URI. After listener recovery, retry preserved the version
and the reader kept verified bytes after writer shutdown. Confirmation proves
one peer held a copy at that time. Recipient authorization and eventual Inbox
delivery are separate checks.

External storage, delegation, startup trust and pinned reads remain simulated.
No live agent receipt was measured. Reverting the change restores the previous
read paths and UI without a storage migration.
