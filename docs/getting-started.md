# Getting started

## Install

```sh
cargo install rwr
```

Re-run the same line to update. There is no index, cache, or config to set up,
and the built-in rules are compiled into the binary.

## Three verbs

```sh
rwr 'foo($A)' app/          # find    — read-only
rwr check <rule> app/       # preview — what would change; never writes
rwr rewrite <rule> app/     # apply   — writes to disk
```

Writing always requires typing `rewrite`, so the terse form can never surprise
you. Trailing arguments are paths, rg-style.

## Find a shape

```sh
rwr 'Account.find($ID)'
rwr '$R.select { |$X| $B }.first' app/services
```

`$NAME` captures one node, `*$NAME` a run of them, `_` and `*_` match without
capturing. All four are valid Ruby, so a pattern stays copy-pasteable from real
code. `$NAME` takes a splat argument too (`*xs`, `**opts`, `key: 1`), and a
rewrite may write it back only where it spreads, such as an argument list
([A capture that holds a splat](writing-rules.md#a-capture-that-holds-a-splat)).

### Python (experimental)

`find` also searches `.py` and `.pyi` files, with the same placeholders:

```sh
rwr '$X.filter(*$A).first()' app/
rwr find --lang python 'Account.objects' .
```

- Each file is parsed by its extension, and every match carries `lang`. A
  pattern that is valid in only one language searches that language's files
  and says how many files of the other it did not search. `--lang ruby|python`
  restricts a run to one.
- `*$A` is a run of arguments, or of list, tuple and set elements. As in
  Ruby, `f(*_)` is any call to `f`, keyword arguments included. Once a
  pattern names a keyword (`f(*_, a=$A)`) or has `**$K`, `*` takes positional
  arguments only and `**$K` takes the keyword arguments the pattern does not
  name. Keyword arguments match by name, in any order. `$A` takes a starred
  element as it does in Ruby: `f($A)` matches `f(*xs)`, and a template may
  write it back only where it spreads
  ([A capture that holds a splat](writing-rules.md#a-capture-that-holds-a-splat)).
- A pattern is one expression or one simple statement (`return None`,
  `$V = None`, `assert $X`). A compound statement (`def`, `class`, `if`,
  `try`) is refused, and so is a placeholder inside a comprehension, an
  f-string, a lambda's parameters or a keyword argument's name.
- A pattern matches what it spells. `get_name` alone is a bare name, so it
  doesn't match `w.get_name()`; write `$X.get_name()`.
- `_` is a wildcard, so `_("text")` (gettext) matches every one-argument call.
- `check` and `rewrite` run Python too: an inline pattern and template run on
  each language they are valid in, and a rule file says `lang: python`
  ([Writing rules](writing-rules.md#python-rules-experimental)).
- Not built yet for Python: residue. A Python `find` says so in
  `not_computed`; `check` and `rewrite` don't say it at all. `# rwr:ignore`
  reads as in Ruby ([Suppressing findings](suppressing.md#in-python)); `find`
  honours none in either language, since a bare pattern has no rule id. `Account#name` is a
  Ruby method; `--lang python` refuses it.
- Skipped unless `--include-vendored`: `vendor`, `.venv`, `venv`,
  `site-packages`, `__pycache__`, `.tox`, `node_modules`. Ruby's `tmp` and
  `log` (skipped only at the repository root) are not on the list: in Python
  those are ordinary package names.

**Renaming a Python method is a call-site rewrite.** There is no Python
designator yet, so `Widget#get_name` refuses, and `def` can't be a pattern:

```sh ignore
rwr rewrite '$X.get_name()' -r '$X.name()' app/
rg -w get_name app/      # what rwr didn't see
```

That moves every `.get_name()` call, on any class: without receiver narrowing, a
`Gadget.get_name()` moves too, so read the diff. The template is written as
typed, so `-r '$X.name'` turns a call into an attribute read — a different
program. The `def`, the docstring, comments and `getattr(w, "get_name")` are
yours: rwr doesn't report them, so `rg` is how you find them.

## Find a method

Where a method is used is a different question from where a shape appears. Ask it
in Ruby's own notation — `#` for an instance method, `.` for a class method:

```sh
rwr find 'Account#display_name' app/
```

That reports the definition, calls on a receiver that resolves to `Account` or a
subclass, `send(:display_name)`, the `attr_*` and visibility macros, and
implicit-self calls inside the class — and leaves `Company#display_name` alone.
Anything it could not tie to the method is reported as residue rather than
claimed as a match.

The enclosing body decides which method a macro configures: `attr_accessor
:display_name` in the class body is `Account#display_name`, and the identical
line inside `class << self` is `Account.display_name`. Same bytes, different
method, so each designator reaches only its own.

A pattern is Ruby and `#` starts a comment, so the notation is the only way to
say this. Going the other way, the two-part form always means the method, so
write `Account.display_name()` when you want the literal call shape.

Operator and writer methods — `==`, `<=>`, `[]`, `display_name=` — are not
supported through the notation yet. rwr names the offending method and refuses at
exit 5, rather than reading `Account#==` as a pattern, where it would silently
have meant the bare constant `Account`. A plain pattern still finds the
definition — `rwr find 'def ==(*$A); $B; end' app/` — but that is a shape match,
without the receiver narrowing or the residue account the notation gives you.

### Namespaced classes

An unqualified class name means the class of exactly that name if the run can
see one, and otherwise the single class whose qualified name ends with it. So
`Account#display_name` finds `Billing::Account` in a codebase that has only
that one — and means the top-level `Account`, and not `Billing::Account`, in one
that has both.

When several classes share a last segment and none is top-level — nine
`…::LogSubscriber`s and no plain one — the short name matches none of them.
Picking one would be a rename applied to the wrong class, which is the failure
the whole tool exists to prevent, so rwr picks none and you write the qualified
name: `ActiveSupport::LogSubscriber#logger`.

**An ambiguous name looks exactly like a missing one** — zero sites, exit 1, and
nothing saying why. So when a designator you expected to hit comes back empty,
qualify it before concluding the method isn't there.

Constants written in your source resolve the way Ruby resolves them, against the
enclosing module nesting.

## Change something

```sh
rwr check 'foo($A)' -r 'bar($A)' app/     # preview
rwr rewrite 'foo($A)' -r 'bar($A)' app/   # apply
```

`check` names each file and counts the sites in it. It does not print a diff.

## Delete something

```sh
rwr rewrite 'def legacy_total(*$A); $B; end' -d app/
```

Deletion takes the whole unit — the definition, the comment written directly
above it, and one of the blank lines that separated it, so the survivors keep
their spacing. `-r ''` means the same thing. A match that does not occupy whole
lines is refused: deleting `a.name` out of `x = a.name` would leave `x = `,
which swallows the line below and still parses.

**Write the parameter list as `(*$A)`.** A pattern matches arity exactly, so
`def legacy_total($A)` finds only the one-parameter version and `def legacy_total`
only the zero-parameter one. `*$A` captures a run, so it covers every arity.
Get it wrong and the method comes back as residue, the file keeps every byte,
and — because `rewrite` never exits 1 — the run still exits 0. A deletion that
deleted nothing and a deletion that worked have the same exit code, so read the
output, not the status.

## Rename a method

The common case has a one-line spelling, in Ruby's own notation:

```yaml
# rename.yml
method: Account#display_name    # `#` instance, `.` class — different methods
rename: full_name
```

```sh
rwr check rename.yml app/      # what it would touch, and what it could not
rwr rewrite rename.yml app/    # then apply
```

Two commands, not one chained with `&&`. `check` exits **1** when there is work
to do, so `check && rewrite` would rename only when there was nothing to rename.
The polarity is what makes `check` usable as a CI gate, and it is the opposite of
what a shell pipeline reads like.

The `method:` line expands to the whole rename — the definition, subclass
overrides, calls on a receiver that resolves to `Account`, and implicit-self
calls inside the class. It leaves `Company#display_name` and
`Account.display_name` alone, because those are different methods. A call whose
receiver doesn't resolve, such as an untyped parameter `account`, comes back as
residue ([Finish a rename by hand](#finish-a-rename-by-hand)).

### A definition a concern contributes

A method defined in a module the class includes is the class's method, written in
another file, so the rename moves it:

```ruby
module Suspensions          # def suspended? here is Account#suspended?
  def suspended?; true; end
end
class Account
  include Suspensions
end
```

**Unless another class includes the same module.** Then the definition is
`Invoice`'s too, and moving it would rename a method you did not ask about —
while `invoice.suspended?` stays behind, because the rename narrows receivers to
`Account`. rwr leaves the definition alone, reports it as residue, and exits 1
rather than completing a rename that is quietly wider than the one you typed. To
rename it for everybody, edit the module and run the rename once per includer.

`extend` is not `include`: it puts the module's methods on the class's *singleton*
table, so `Account.find_it` comes from `def find_it` in an extended module. That
definition is still reported rather than moved.

### `attr_accessor` and the writer

`attr_accessor :label` defines `label` **and** `label=` from one symbol, so
renaming it to `caption` renames both — and the rename carries the `w.label = 1`
call sites with it. A hand-written `def label=` is a separate method: the rename
leaves it, and its callers, exactly where they are. An `attr_accessor` in
`class << self`, renamed as `Widget.label`, carries `Widget.label = 1` and
`self.label = 1` the same way.

An operator assignment — `w.label += 1`, `||=`, `&&=` — calls `label` and
`label=` at once, so it moves with an `attr_accessor` rename. Where only the
reader would move (a hand-written `def label=`, or a writer rwr cannot see), the
rename is refused at that line rather than half-applied. Spell the site out —
`w.label = w.label + 1` — and rerun.

### `attr_*` and its instance variable

`attr_reader :label` reads `@label`, so renaming it to `caption` without the
variable would leave `caption` reading `@caption`, which nothing sets. Every
`attr_*` rename therefore moves `@label` too: its reads, writes and `+=`/`||=`
in the instance methods of the class, its subclasses, and a concern only they
include. A hand-written `def label; @label; end` names its variable by
convention only, so renaming it leaves `@label` alone.

Where rwr cannot move the variable safely, the rename is refused (exit 5) and
nothing is written:

- `@caption` is already a variable of those instances, written or named as
  `:@caption` (`instance_variable_set(:@caption, x)`), so the two would merge;
- `@label` is an assignment target (`@label, @x = ...`, `rescue => @label`):
  assign it on its own line and rerun;
- an ancestor, or a module also included elsewhere, uses `@label`: its methods
  run on objects the rename does not cover;
- the `attr_*` is a module's, and `@label` or the new name is used anywhere
  rwr cannot show belongs to another object: a class that includes or extends
  the module (directly, through another module, or through `send(:include)`), a
  subclass or base class of one, the module itself when it uses `extend self`
  or `module_function`, or a block that rebinds `self` to something rwr cannot
  name (`obj.instance_eval`, `Class.new do`);
- the new name ends in `?` or `!`, which no `attr_*` can declare: write a
  `def` and rerun;
- a `Class.new(Widget) do ... end` block outside the class uses `@label` or
  the new name: an anonymous subclass rwr cannot name;
- a block sent to the class from outside it (`Widget.class_eval do`,
  `Widget.send(:define_method, :x) { }`) uses `@label`.

A `@label` in a class that shares nothing with the anchor is another
object's variable and stays, and so is one in a block written there: rwr reads
a block's `self` as the class it is sent to, or else the code around it.

A `@label` in a class method is the class object's own variable and is left
alone. One in a block that may run with another `self` (a `before_save { }`
in the class body, `define_method`, `instance_eval`) is reported as
`instance_variable` residue, and so is `instance_variable_get(:@label)`, as a
`symbol`. A view's `@label` is its controller's variable, not the model's, and
is not reported.

An `attr_*` inside `class << self` (renamed as `Widget.label`) reads the class
object's `@label`, which rwr does not move. Where the class or a subclass uses
`@label` or the new name outside an instance method (the class body, a class
method, a class-body block), the rename is refused (exit 5). So is one in a
module the class extends, or named in reflection on the class
(`Widget.instance_variable_set(:@label, 1)`).

## Read the residue report

Anything rwr could not account for — a symbol reaching `delegate`, a
`send("display_name")`, a call whose receiver it could not resolve, a doc comment
still naming the old method — is listed with its file, line, and classification.
Those are the sites that will break or go stale, and handling them is part of
finishing the rename.

It prints unconditionally. The account of what rwr could not see is the product,
not a diagnostic, so it is never behind a verbosity flag.

**It prints on stderr.** The matches and the per-file counts go to stdout; the
residue report, the blind-spot warnings and the `read … as` line go to stderr.
A script that captures stdout alone sees `rewrote 3 site(s)` and exit 0, and
never learns that four sites need a human. Capture both, or use `-j`, which puts
everything in one document on stdout.

Each entry carries a `context` saying what kind of occurrence it is, which is
what to triage on:

| context | what it is | does it break? |
|---|---|---|
| `call` | a call by that name whose receiver rwr could not resolve | maybe — it may be a different class's method |
| `symbol` | a symbol handed to something that dispatches (`delegate`, `send`, a serializer) | usually |
| `definition` | another definition of the name | depends — an override breaks, an unrelated class's method does not |
| `string` | a string that *is* the name | maybe — `send("x")` breaks, a SQL column does not |
| `prose` | the name inside a longer string or regexp — `raise ArgumentError, "display_name needs a Router"` | no, but it is now stale |
| `comment` | the name in a Ruby comment | no, but it is now stale |
| `text` | found by text search in a template rwr cannot parse | weaker evidence than anything above |
| `dynamic` | a dispatch on a *computed* name, in this class | unknowable — this is rwr saying it is blind here |
| `instance_variable` | an `attr_*`'s `@name` in a block that may run with another `self` | yes, if that block runs on an instance |

**The class you name sets how far prose and comments are searched.** Those two
are kept inside that class, its contributors and its subclasses — unscoped,
renaming a name as ordinary as `name` would report every sentence in the
repository containing the word. So `Account#display_name` reports the error
message *inside* `Account` and not the spec description outside it. Calls are not
scoped this way: a call is a reach wherever it lives.

The classless form has no class to scope by, which makes it the wide net:

```sh
rwr find '#display_name'          # every mention, spec descriptions included
```

rwr deliberately does not put a confidence number on these. Measured against the
testbed's ground truth, `definition` splits evenly between breaking and not, and
`string`, `text` and `dynamic` have too few samples to support a figure — a score
derived from that would read like a measurement and be a guess.

**Residue is Ruby only, and needs a definition to anchor on.** A `find` that
names a method computes it, and so does a `check` or `rewrite` that renames or
deletes a definition: a designator (`Account#display_name`) or a `def` pattern.
A rule that rewrites only call sites (`$R.display_name` → `$R.full_name`)
doesn't look for leftovers, and neither does any Python run. For a rename, use
the designator in Ruby; in Python, `rg` for the old name.

In `-j`, `residue` has three states rather than two. Present with entries:
these need a human. Present and empty: rwr looked and found nothing left over.
**Absent**: rwr didn't look. That is right for a `return nil` → `return` rule,
which has no leftovers by construction, and wrong to read as "complete" for a
call-site or Python rename, where the leftovers are there and unreported.

### Finish a rename by hand

A rename whose receivers don't resolve moves the definition and the
implicit-self calls, lists the rest as residue, and exits 0:

```
app/models/account.rb: rewrote 2 site(s)

4 occurrence(s) `Account#display_name` could not account for (3 call, 1 comment):
  app/models/account.rb:2:17: Comment:   # Returns the display_name
  app/services/greeter.rb:3:11: Call:     "Hi #{account.display_name}"
  app/services/greeter.rb:7:5: Call:     account&.display_name
  app/views/accounts/show.html.erb:1:9: Call: <h1><%= account.display_name %></h1>
```

The comment is yours to edit. If every call really is on an `Account`, finish
with a rule that names the calls without a receiver type. `.` and `&.` are
separate patterns ([`.` and `&.`](writing-rules.md#-and-)), so it is two:

```yaml
# finish.yml
- match:   $R.display_name
  rewrite: $R.full_name
- match:   $R&.display_name
  rewrite: $R&.full_name
```

```sh ignore
rwr check finish.yml app/       # greeter.rb: 2 sites, show.html.erb: 1
rwr rewrite finish.yml app/
rwr find '#display_name' app/   # exit 1 once no call is left
```

The ERB view moves with the rest, and its HTML keeps every byte. This rule has
no receiver narrowing, so it would also rename a `Company#display_name` call:
run it only after reading the residue list, and scope it to the paths that list
names. If the receivers can be typed, a Sorbet `sig { params(account: Account) }`
lets the designator resolve them itself. Residue never moves the exit code, so
a `check` of the designator exits 0 once nothing is left to rewrite, even with
a stale comment still listed.

## The rest of the blind spots

Residue is what rwr read and could not attribute. Four more kinds of gap say what
it never read at all, on every report from every verb:

| Field | What it means |
|---|---|
| `unparsed` | a Ruby file with a syntax error — nothing in it was searched |
| `unreadable` | a file rwr could not open, usually permissions — likewise |
| `templates_skipped` / `template_residue` | a template rwr cannot parse (Haml, Slim, ERB whose tags do not stitch into Ruby): no rule searched it, and a rename text-searches it instead; grep-grade evidence |
| `unknown_suppressions` | a `# rwr:ignore` naming a rule this run does not have, so it suppressed nothing — see [suppressing findings](suppressing.md) |

`unparsed` and `unreadable` are the same blind spot with opposite fixes — one is
the file's problem, the other your permissions' — which is why they are separate
lists. Neither changes the exit code: eighty matches plus one unreadable vendored
file is a successful run with a gap declared in it.

## Limits

Generated code can nest deeper than any person writes. rwr searches nesting up
to Prism's own limit (a file past it is listed in `unparsed`), with one
exception: a single Ruby expression of more than about 200,000 terms, such as
a generated `a + b + c + …` chain, can still overflow the stack and abort the
run without a report. Leave such files out of the paths you pass.

A long `&&` or `||` chain parses in time that grows with the square of its
length: a chain of 40,000 takes a couple of seconds, and 160,000 about half a
minute.

## Apply the built-in rules

```sh
rwr check all app/                 # every safe rule, read-only
rwr check performance app/         # one family
rwr check style/return-nil app/    # one rule
rwr rewrite all app/               # apply
```

Rules that can change behaviour are held back, and the run says how many; `-e`
prints the reason for each. `--unsafe` includes them; read the reasons first.
The pack and its safety notes: [rules/README.md](../rules/README.md).
`slop`, lints for shapes generated code leaves behind, is opt-in: `all` names
it without running it, and `rwr check slop` runs it. Its findings are worth a
look, not necessarily wrong: each says what makes it real, and none fails
`check`. `webmock`, which tidies WebMock stubs, is opt-in too:
`rwr check webmock spec/`.

## Gate a change in CI

Restrict the run to lines the change touched, so a rule with two thousand
pre-existing sites does not fail a pull request that added three:

```sh
rwr check all --diff                          # not committed yet
rwr check all --since "origin/$GITHUB_BASE_REF"   # what this branch introduces
rwr check all --since main --diff             # both
rwr check all app/x.rb:3-15                   # or name the lines yourself
```

A scope names lines, and a site is in it when the **bytes the rule would write**
fall on one of them — not when the code it matched happens to span one. A rename
matches a whole `def … end` and writes only the signature, so editing line 40 of
a method does not put its signature on line 12 in scope.
ERB templates are scoped the same way, by the template line the edit lands on.

The other direction is not free. A site is rewritten whole or not at all, so
naming one line of an expression that spans three writes all three:

```ruby
result = things
  .select { |t| t.active? }    # name this line
  .first                       # and this one is rewritten too
```

rwr says so rather than leaving it to the diff — one line per site on stderr,
and `wrote_beyond_scope` in `-j`, present only when it happened.

**Residue is not scoped.** The sites are; the account of what rwr could not tie
to the rule is computed over each whole file it read. An occurrence it could not
resolve — a `public_send`, a name in prose, a template it cannot parse — has no
reliable relationship to the lines your change touched, and hiding one because
it sits ten lines away would defeat the point of reporting it. Residue does not
move the exit code, so it never fails the gate on its own.

## Exit codes

| Code | Means |
|---|---|
| 0 | matched (`find`) / clean (`check`) / ran (`rewrite`) |
| 1 | no match (`find`) / there is work to do (`check`) |
| 2 | usage or I/O error, a path that does not exist included |
| 3 | the pattern or rule is wrong, or nothing in scope was searched |
| 4 | retryable — an edit sat inside a wider one; **run again** |
| 5 | refused — rwr declined to guess |

**A refusal is per file.** A refused file keeps its bytes and is listed under
`refused` in `-j`, with the reason and, where it has one, the line. Every other
file is still written. A rename is the exception: it is one edit across many
files, so a refusal anywhere in it refuses the whole rename and nothing is
written.

`rewrite` never exits 1: having applied whatever there was to apply is success.
It reports falling short with 4 or 5 instead. So a rewrite that matched nothing
and a rewrite that changed the whole repository both exit 0 — branch on the
output, not the status. Only `rewrite` exits 4; `check` writes nothing, so it has
nothing to defer.

Add `-j` whenever something will parse the output. `-J` is the same document
printed on a single line, for a consumer that reads line by line.
