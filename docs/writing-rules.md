# Writing rules

A rule is a YAML file. `match:` and `rewrite:` are Ruby with metavariables;
`where:` adds what syntax cannot say.

```yaml
description: What this is for.
match: $R.$SEL { |$P| $B }.first
where:
  $SEL:
    name: [select, find_all]     # one rule covers both synonyms
  $R:
    type: Array                  # receiver must resolve to this class
rewrite: $R.detect { |$P| $B }
```

Point `rwr` at the file, a directory of them, or a built-in name:

```sh
rwr check my-rules/ app/
rwr check my-rules/detect.yml app/
```

A real path wins over a built-in name, so your own pack is selected the same way
the shipped one is — a pack *is* a directory.

## Renaming a method, in one line

A rename is not one shape, so it is not one `match:`. The method is defined in
three spellings, called on an explicit receiver, called on implicit self, handed
to `send`, and named as a symbol by `attr_accessor` and friends — and a rename
that reaches some of those and not others leaves a `NoMethodError` behind.

So it has its own key, written in Ruby's own notation:

```yaml
method: Account#display_name    # `#` instance, `.` class — different methods
rename: full_name
```

That one line expands to the whole rule set. `#` and `.` are the distinction
Ruby itself draws, and rwr keeps it: renaming `Account#display_name` leaves
`Account.display_name` and `Company#display_name` alone.

You do not need a file for a plain one — the same notation works as the
argument, and means the same sites:

```sh
rwr find 'Account#display_name' app/                    # where is it?
rwr rewrite 'Account#display_name' -r full_name app/    # rename it
```

Write the file when the rename needs fixtures, or a `description:` worth
keeping.

**`rename:` is optional.** Without it you get a finding: every site of the
method, reported, with no edit proposed. Which is the same thing `rwr find`
gives you, from the same rule set — the report and the rename are one list, so a
preview cannot cover less than the apply.

**A rename target must be a Ruby method name.** `rename: "Account.other"` or a
stray space is refused, because the alternative is worse than an error: the
expansion would build templates that cannot match, every site would come back as
residue, and the run would exit 0 looking clean.

## Hashes and keyword arguments

Entries match by key, in any order, the way Ruby looks them up. `**$REST`
takes every entry nothing else in the pattern matched, so one pattern reaches a
key wherever it was written:

```sh
rwr find '$S.to_return(status: 200, **$REST)' spec/
```

That finds `to_return(status: 200, body: b)` and `to_return(body: b, status: 200)`
alike. Without a rest the keys must be exactly these. `status:` and
`:status =>` are one key; `'status' =>` is another.

**Where order is meaning, it still counts.** Positional arguments and arrays
match in order. So does a hash pattern with two rests, since the only thing a
second rest adds is a position. And a source hash holding `**opts` or a
repeated key -- where a later entry overrides an earlier one -- is not matched
by a pattern that does not position its entries, because rwr cannot see which
key wins.

**A rewrite never moves an entry.** Moving one changes what evaluates first and
the order the hash iterates in. So when the source's order differs from the
pattern's, each entry the template keeps is edited where it stands and each it
drops is deleted:

```yaml
match:   '$S.to_return(body: $B.to_json, **$REST)'
rewrite: '$S.to_return_json(body: $B, **$REST)'
tests:
  - input:  "s.to_return(status: 200, body: b.to_json)\n"
    output: "s.to_return_json(status: 200, body: b)\n"
```

A template that adds an entry or lists them in another order than the pattern
has no place to edit through, so on such a site rwr refuses the file rather than
pick an order. Against a source already in the pattern's order, the template's
order applies as written.

## `.` and `&.`

A pattern's `.` matches only `.`, and `&.` only `&.`: they differ on nil, so a
rule that means both is two rules in one file, one per operator.

```yaml
- match:   $R.legacy_name
  rewrite: $R.modern_name
- match:   $R&.legacy_name
  rewrite: $R&.modern_name
```

A method designator (`Account#legacy_name`) already writes both.

## Bare `*`, `**` and `&`

A bare `*`, `**` or `&` is Ruby's anonymous forwarding, and in a pattern it is a
wildcard: `*` a run of arguments, `**` the entries nothing else matched, `&` a
block-pass argument. In `rewrite:` it forwards exactly what the same sigil
matched, as `def m(*) = foo(*)` does in Ruby:

```yaml
match:   '$S.to_return(status: 200, **)'
rewrite: '$S.to_return(**)'
tests:
  - input:  "s.to_return(body: 'x', status: 200, headers: h)\n"
    output: "s.to_return(body: 'x', headers: h)\n"
```

`**` matches what `**$REST` does; it just needs no name. A pattern holds one of
each, as a method declares one of each -- name any others (`*$REST`). A bare
sigil in `rewrite:` that `match:` lacks has nothing to forward and is an error.

In a parameter list, `*` is any run of positional parameters, `**` any run of
keyword ones, and `&` the block parameter or none. Keywords match by name in any
order: `legacy:` only a required keyword, `legacy: _` only an optional one.
Positional parameters are as exact: `$A` only a required one, `$A = _` only an
optional one. A definition needs a body to be Ruby, and `= _` matches any body,
endless or not:

```yaml
match:   'def fetch(*, legacy:, **) = _'
rewrite: 'def fetch(*, **) = _'
tests:
  - input:  "def fetch(url, legacy:, timeout: 5)\n  get(url)\nend\n"
    output: "def fetch(url, timeout: 5)\n  get(url)\nend\n"
  - input:  "def fetch(url, legacy:, &blk) = get(url, &blk)\n"
    unchanged: true    # no `&` in the pattern, so no block parameter
```

```yaml
match:   'def fetch($A, $B = _, *) = _'
rewrite: 'def fetch($A, *) = _'
tests:
  - input:  "def fetch(url, retries = 3, *rest)\n  get(url)\nend\n"
    output: "def fetch(url, *rest)\n  get(url)\nend\n"
  - input:  "def fetch(url, retries) = get(url)\n"
    unchanged: true    # `$B = _` is only an optional parameter
```

Alone, `def fetch(*) = _` is any parameter list.

## A capture that holds a splat

`$A` takes one argument, whatever it is, a splat included. `f($A)` matches
`f(*xs)` in Ruby and Python, and in Ruby `f(**opts)` and `f(key: 1)` too. In
Python `**kw` is a keyword argument, which only `**$K` takes. So a rename
reaches every call.

A splat is not a value, so a template may write it only where it spreads, the
same in both languages:

- `*xs` as a call argument or a list element (Ruby array; Python list, tuple
  or set). `f($A)` to `g(h($A))` writes `g(h(*xs))`, which spreads into `h`. In
  Ruby, `x[...]`, `super(...)` and `yield(...)` take arguments too.
- Ruby's `**opts` or `key: 1` only as a call's last argument. Written as an
  array element it would be a hash.

Anywhere else (`$A + 1`, `x = $A`, `$A.foo`, a hash value, a keyword
argument's value, a subscript, a conditional, a string interpolation) the file
is refused. The refusal names the capture and the line, in `refused` under `-j`. Write
`$A` only in those places, or rewrite the splat sites by hand. A run (`*$A`)
is unaffected.

## `where:` predicates

| Key | Constrains |
|---|---|
| `name: [a, b]` | the capture is one of these identifiers |
| `name_not: [a, b]` | the capture is none of these — narrow a rule that over-matches |
| `type: Klass` | the receiver resolves to that class |
| `kind: instance\|class` | which method table `type:` means |
| `subclasses: true` | admit descendants of `type:` |
| `same_name_as: $V` | one capture names an identifier the other *reads* — across node kinds, never two literals |
| `is: constant\|symbol\|string\|integer\|array\|hash` | the capture's node kind |
| `length: N` | a string/symbol literal's content, in characters |
| `value: [200, '"200"']` | the capture is one of these literals, each written as Ruby |
| `prefix: [our_pkg., 'our_pkg:']` | the capture is a string literal without interpolation whose value starts with one of these |
| `contains: <pattern>` | a sub-pattern holds somewhere inside the capture |

`scope:` constrains the match as a whole — `inside: Account`, `singleton: true`,
`subclasses: true`, [`last_link: true`](#last_link).

**`type:` only ever narrows.** It resolves a receiver from a constructor
(`Widget.new.foo`), a local or ivar assigned from one, a constant, `self`, and —
where the repo has Sorbet signatures — whatever `sig { returns(X) }` says. A
receiver it *cannot* resolve does **not** match. That is deliberate, and it means
a `type:` rule quietly does less than you might expect; `-e` tells you which
happened:

```
$ rwr check rule.yml app/x.rb:42 -e
app/x.rb:42:3: rule: matched, then declined
  $R bound `whatever` -- receiver did not resolve; `type: Widget` only matches receivers rwr can resolve
```

"Did not resolve" and "resolved to the wrong class" are different problems. The
first may not be fixable by changing the rule.

**`type:` names a class, not a last segment.** A receiver written
`Billing::Account` is `Billing::Account`, so `type: Account` does not match it
unless `Account` is the only class of that name the run can see — the same rule
`inside:` and a `Klass#method` designator follow. Write the namespace when the
repo has more than one.

A signature's type is read the same way, **where the signature is written**:
`sig { returns(Helpers::Thing) }` says `Helpers::Thing`, and a bare
`returns(Thing)` inside `module App` says `App::Thing` if there is one, as Ruby
would read it. A `sig` on `Alpha::Parser#thing` says nothing about
`Beta::Parser#thing`.

## `last_link:`

**`last_link: true` means nothing is called on the match: no `.`, `&.`, `::` or
`[` follows it.** `last_link: false` means something is.

```yaml
match: $S.to_return
scope: { last_link: true }
rewrite: $S
tests:
  - input:  "stub.to_return\n"
    output: "stub\n"
  - input:  "stub.to_return.times(2)\n"
    unchanged: true    # `.times` is called on it
```

A pattern matches an expression wherever it occurs, including as the receiver
of a further call, so without this a rule cannot tell `s.to_return` from the
`s.to_return` inside `s.to_return.then.to_return(x)`. Use it where what follows
the match changes what the rewrite means: deleting a link of a chain, or
changing what a call returns when something is called on the result.

- **Operators are not links.** `x.foo + 1` and `!x.foo` leave `x.foo` the last
  link, as Python's `x.foo() + 1` does. Assignment and argument positions are
  not links either: `a = x.foo` and `f(x.foo)` are last links.
- **Parentheses are transparent, and so is `begin ... end`.** In `(x.foo).bar`
  and `begin; x.foo; end.bar`, `x.foo` is not a last link, and neither is one
  ending a `rescue` or `else` branch. A `begin` with an `else` takes its value
  from the `else`, so there the body's `x.foo` is a last link, as is one in
  `ensure`.
- **A constant lookup is a link.** In `x.foo::Bar`, as in `x.foo::bar`, `x.foo`
  is not a last link.
- **A `do ... end` block binds to the outermost call**, so in
  `f x.foo do ... end` it is `f`'s block and `x.foo` is `f`'s argument, a last
  link. In `x.foo(1) do ... end` the block is `foo`'s own, and part of the match.
- **It does not say the value is unused.** `a = x.foo` is a last link. Whether a
  value is discarded is a question about the statement around the match, and a
  block's last expression is its return value, so rwr does not answer it.

The key means the same in a Python rule, where `.` and `[` are the links. A
Python attribute pattern also matches the method of a call, so `$S.to_return`
matches inside `stub.to_return(1)`; there the match stands for the call, as
the call is one node in Ruby, and `stub.to_return(1).times(2)` is not a last
link. Calling a call's result (`x.foo()()`, Ruby's `x.foo.()`) is a link. A
statement is never called on, so `last_link:` on a statement pattern is refused
at load.

## `value:`

Rules that differ only by a literal collapse into one. Each entry is Ruby, exactly
as you would write it in `match:`, and compares the same way: `200` matches `200`
and `0xC8`, not `200.0`; `'"200"'` matches `"200"` and `'200'`.

```yaml
match:   '$X.join($V)'
where:
  $V: { value: ['""', nil] }
rewrite: '$X.join'
tests:
  - input:  "names.join(\"\")\n"
    output: "names.join\n"
```

**YAML strips its own quotes first.** `"200"` in YAML is the text `200`, which is
Ruby's integer. The Ruby string needs Ruby's quotes inside YAML's: `'"200"'`, and
`'""'` for the empty string. A list naming one value twice is refused, which is
how that slip shows up.

Entries are integers, floats, strings, symbols, `nil`, `true` or `false`. Anything
else is refused, as is `value:` beside another predicate, or on a capture that
binds a name (`$M` in `$R.$M`) or a run (`*$A`) rather than one value.

## `prefix:`

A capture matches when it is a string literal without interpolation whose value
starts with one of the listed strings. The key means the same in Python rules.

The value is what the program sees: escapes are decoded, so `"our\x5Fpkg.x"`
starts with `our_pkg.`, and adjacent literals are joined, so `"our_pkg." "clock"`
does too. A string whose value needs evaluating -- Ruby's `"#{x}"`, a Python
f-string -- does not match, and neither does a symbol, a Python bytes literal or
a variable. `-e` tells a declined site that is none of these -- "not a string
literal without interpolation" -- from a string whose value starts wrong.

A template, not a shipped rule: some projects patch their own modules on
purpose. Copy it and replace `our_pkg`:

```yaml
# patch-own-package.yml
- lang: python
  description: Patches a module of this package.
  match: $M.patch($T, *$A)
  where:
    $T: { prefix: [our_pkg., 'our_pkg:'] }
- lang: python
  description: Patches a module of this package.
  match: patch($T, *$A)
  where:
    $T: { prefix: [our_pkg., 'our_pkg:'] }
```

Two rules, because `mock.patch(...)` and an imported `patch(...)` are different
shapes; `$M` covers `mock`, `unittest.mock` and `mocker`. In Ruby the same idea
reads `match: stub_const($C, *$A)` with `$C: { prefix: ['OurPkg::'] }`.

An empty list is refused, as are an empty string (every string starts with it),
an entry listed twice, `prefix:` beside `value:`, `name:`, `type:`, `type_not:`
or an `is:` other than `string` (none can match a string literal), and `prefix:` on a
capture that binds a name (`$M` in `$R.$M`) or a run (`*$A`) rather than one
value.

## `contains:`

A whole sub-pattern inside a constraint, with shared metavariables required to
refer to the same thing:

```yaml
match: $R.each { |$X| $B }
where:
  $B: { contains: $X.$ASSOC.$FIELD }
```

Inside `{ ... }` a comma, brace or bracket belongs to YAML — quote such a pattern
or use indented keys. rwr refuses loudly rather than running a rule that silently
matches nothing.

## The other keys

| Key | Means |
|---|---|
| `id:` | what the rule is called in reports; defaults to the file's stem, or its path within a pack |
| `ruby:` | the lowest Ruby version this rule's *output* parses on |
| `unsafe:` | why the rewrite can change behaviour (below) |
| `review:` | what makes a finding real, for a lint worth a look rather than wrong on sight (below) |
| `tests:` | fixtures (below) |

An unknown key is refused rather than ignored: `wher:` for `where:` would
otherwise run the rule *without its constraint*.

A designator given on the command line is its own id, so the same rename reports
as `rename` from `rename.yml` and as `Account#display_name` inline — which
matters when you write an `rwr:ignore` against it, or read it back out of a CI
log. See [which id to write](suppressing.md#which-id-to-write).

`ruby: "3.1"` holds the rule back on an older codebase. Nothing else can catch
that — `{foo:}` is a syntax error before 3.1, and Prism parses the output
happily. The codebase's version comes from `.ruby-version`, a Gemfile `ruby`
line, or a gemspec's `required_ruby_version`; `--ruby X.Y` overrides it, and an
undetected version holds the rule back rather than assuming the newest.

## Comments in a template

A comment in `rewrite:` is written, as long as more of the template follows
it — after an argument in a multi-line call, or above a `.then` on the next
line. A template that *ends* in a comment is refused at load: spliced into
`resp = old_fetch(url).json`, a trailing `# TODO` would comment out the
`.json`. Put the note inside the template, or leave it out.

## Rules that only report

A rule with no `rewrite:` is a **finding**: it prints its matches with its
`description`, proposes no edit, and still exits 1 so a gate can act on it. Use
it where the right answer depends on something rwr cannot see.

When a match is worth a look but not wrong on sight, mark it `review:` and say
what makes one real:

```yaml
review: >-
  Real when the rescued call can fail for a reason nobody meant to allow.
```

Its findings print in their own block, "worth a look, not necessarily wrong",
under that sentence; `-j` carries it on each one as `review`; and they do not
make `check` exit 1. Write the reason for someone deciding about one finding:
what to look at, and what they would see if it is real. A review rule cannot
also have `rewrite:`, and rules sharing an id must agree on it.

## Sets

A file may hold one rule or a list. A list applies in order, each rule seeing the
last one's output — which is what makes a rename work, since a definition and its
call sites are different shapes.

## Unsafe rules

```yaml
unsafe: >-
  Assumes an ActiveRecord relation. `where` on anything else is a different
  method entirely.
```

Present means unsafe, and the value is the reason — there is no boolean to set
without saying what for. Held back unless `--unsafe`, and the run prints the
reason of every unsafe rule that fired.

## Fixtures

A rule can carry its own tests, so an rwr upgrade cannot quietly change what it
does to real code:

```yaml
tests:
  - input: "a = xs.select { |x| x.ok? }.first\n"
    output: "a = xs.detect { |x| x.ok? }\n"
  - input: "a = xs.select { |x| x.ok? }.last\n"
    unchanged: true          # the negative case
```

```sh
rwr test my-rules/        # exits 1 with a diff on a failure
rwr test my-rules/ -j     # for CI
```

A finding rule asserts `finds: N` instead of `output:`, and `finds: 0` is its
negative case:

```yaml
description: Use the logger.
match: puts(*$A)
tests:
  - input: "puts('hi')\n"
    finds: 1
  - input: "log('hi')\n"
    finds: 0
```

A rule that moves a *name* can assert `residue: N` — how many occurrences it
should be unable to account for:

```yaml
tests:
  - input: |
      class Account
        def display_name
          @n
        end

        def go
          other.send(:display_name)
        end
      end
    residue: 1        # the symbol handed to `send` cannot be converted
```

That is the half of a rename that decides whether the change is safe to ship;
without it a fixture pins only what the rule rewrote. `residue:` on a rule that
moves no name is refused — it would pass at zero forever. A case may assert
several things at once, and all of them are checked. A pack that declares no
fixtures at all is an error, not a pass.

A rule only has residue to report when it knows which *one* name is moving. A
pattern that spells the name does — `def display_name`, `attr_reader
:display_name`. `def $M($A); $B; end` does not: the metavariable fixes no name,
so the rule has nothing to search for, and `residue: 0` is the honest
expectation rather than a sign it missed nothing.

Refused rather than run, because each would let a fixture pass without claiming
anything: a case that asserts nothing, `output:` together with `unchanged:`,
`unchanged: false`, `finds:` on a rule that rewrites, and `output:`/`unchanged:`
on a rule that only reports. A snippet that does not parse **fails** — otherwise
a typo'd fixture passes every negative assertion.

`output:` is compared byte for byte, the trailing newline included. The snippet
is evaluated as a whole file, so a rule needing a class or a `type:` receiver
writes that into its own input:

```yaml
tests:
  - input: |
      a = Account.new
      a.legacy_total
    output: |
      a = Account.new
      a.total
```

**Write the expectation from what the rule is for**, never by pasting what it
currently produces. A fixture written after the behaviour records bugs as
expectations — which has happened in this repo, and is why the testbed is written
from the Ruby side instead.

## Python rules (experimental)

A rule runs on Python files when it says so, and only then:

```yaml
lang: python
id: py/has-key
match: $D.has_key($K)
rewrite: $K in $D
tests:
  - input: "if d.has_key(k):\n    pass\n"
    output: "if k in d:\n    pass\n"
```

```sh
rwr check python-rule.yml
rwr test python-rule.yml
rwr rewrite '$D.has_key($K)' -r '$K in $D'
```

A rule without `lang:` is Ruby and never touches a `.py` file, even where its
pattern happens to parse as Python. A file holds rules of one language. The
inline form runs on each language where both pattern and template are valid.
Where the pattern is not valid in a language, that language's files are named
in `not_searched`. Where the pattern matches but the template cannot be written
(a deletion, or Ruby that is not Python), each file holding a match is refused,
exit 5, and the other language is still written. A rule set names the files
of a language it has no rule for the same way, and if that leaves nothing in
scope searched -- a Ruby pack over a Python-only tree -- the run exits 3.

- **Keys.** `match:`, `rewrite:`, `where:` with `name:`, `name_not:`,
  `value:` and `prefix:`, `scope:` with `last_link:`, `tests:`, `unsafe:`, `review:`, `id:`, `description:`. `value:` entries are
  Python literals: `[200, '"200"', None]`. Keys that read Ruby semantics --
  `type:`, `type_not:`, `kind:`, `subclasses:`, `is:`, `length:`, the other
  `scope:` keys, `ruby:`, `method:` -- are refused at load, and so, for now, are `contains:`
  and `same_name_as:`.
- **A pattern or template is one expression or one simple statement**:
  `return`, `raise`, `assert`, `del`, an assignment, an import, or an
  expression. A compound statement (`if`, `try`, `def` ...) or several
  statements are refused, and so is a placeholder inside an `import`, `global`,
  `nonlocal` or `type` statement: write those out literally. A statement
  pattern matches that statement at any depth, field for field: `$V = 1` does
  not match `a = b = 1`, and `return` is not `return None`.
- **A statement template replaces a whole statement.** At a statement
  pattern's match it replaces the statement, leaving a `;` sibling and a
  trailing comment where they were. At an expression pattern's match it is
  written only where that expression is the whole statement:

  ```yaml
  lang: python
  match: self.assertEqual($A, $B)
  rewrite: assert $A == $B
  ```

  rewrites `self.assertEqual(a, b)` on its own line and refuses the file
  holding `x = self.assertEqual(a, b)` or `lambda: self.assertEqual(a, b)`,
  exit 5. A bare `assert` reports a readable failure only under pytest, so this
  belongs to a pytest migration; a helper such as `eq_($A, $B)` converts the
  same way. A template that writes
  `return`, `break` or `continue` where CPython will not compile it is refused
  too, and so, with CPython's message, is a rewrite that leaves a late or
  unknown `from __future__` import, `import *` outside module level, `return`
  or a loop jump leaving an `except*` block, an annotated `global` or
  `nonlocal` name, a write to `__debug__` or a repeated keyword argument. One that writes `global`
  or `nonlocal` is refused at load.
- **Deletion is not supported in Python.** A comment must sit inside the
  template's own brackets, such as after an argument in a multi-line call: a
  trailing `# TODO` would comment out the rest of each site's line, so it is
  refused at load.
- **Each capture keeps its own text.** The rest of the match is written as the
  template spells it, so `f( a )` rewritten to `g($X)` becomes `g(a)`.
- **Parentheses.** A match never includes the parentheses around it, so they
  stay. rwr adds one pair only where the result would otherwise bind
  differently: `$A.add($B)` to `$A + $B` turns `a.add(b) * 2` into
  `(a + b) * 2`.
- **Multi-line templates** are indented to the line the match is on, except
  lines inside a string, whose value would change.
- **Refused, rather than guessed:** keyword arguments that matched in another
  order than the source has them, a comment inside the match that no capture
  writes back, a template that writes a quote, backslash, `#` or newline of its
  own inside an f-string's braces, and any edit inside an f-string's `{expr=}`
  field, which prints its own source text. A rewritten file must reparse, or
  none of its edits are written.

## There are no per-rule options

A rule is four lines of YAML, so the rule *is* the option. Want the opposite
direction? Copy the file and swap `match:` with `rewrite:`.
