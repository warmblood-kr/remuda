local highlighted = remuda.expect_option(
    "  Update available\n› 1. Update now\n  2. Skip\n",
    function(label) return label == "Update now" end
)
assert(highlighted == "1", "the highlighted UTF-8 option marker must be stripped")

local boxed = remuda.expect_option(
    "┌ Options\n│ ❯ 2. Foo\n│   3. Bar\n└\n",
    function(label) return label == "Foo" end
)
assert(boxed == "2", "box and selection markers must both be stripped as whole characters")
return highlighted .. "," .. boxed
