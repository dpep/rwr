---
name: rwr
description: Find or change Ruby (and, experimentally, Python) by structure with the `rwr` CLI. Use for "find every place that calls X", "where is this shape of code used", "rename this method everywhere", "apply hash shorthand / return nil / performance fixes", linting or modernizing a codebase in bulk, or any Ruby or Python refactor where a regex would hit comments and strings. Scales to a whole codebase without giving up precision — it matches the parse tree, never the text, and refuses rather than guessing. Prefer over sed/rg for reading or editing Ruby or Python by shape.
---

# rwr — structural search and rewrite for Ruby and Python

`rwr` is a power tool for refactoring Ruby codebases — a scalpel at scale. It's
`rg`/`sed` for *programs* rather than *text*: it parses the source, so
a comment, a string literal, or a heredoc body that happens to contain your
pattern is not a match. Reach for it whenever the goal is **"change this shape of
Ruby everywhere"** — the bigger the codebase, the more it beats doing it by hand
or by regex. Python works too (experimental); see below for what it lacks.

Its contract, which is what makes it usable unattended:

- **It refuses rather than guesses.** Ambiguity produces a diagnostic and leaves
  that file untouched. A refusal costs a round trip; a wrong rewrite costs trust.
- **It never silently drops an edit.** If something didn't apply, it says so and
  the exit code reflects it.
- **It reports what it could not see**, unconditionally — the `attr_reader
  :display_name` a rename would break is listed, not hidden behind `--verbose`.
- **Diffs are minimal.** Untouched code keeps its bytes, including layout and
  heredocs.

## Three verbs, and the verb carries the mode

```sh
rwr 'foo($A)' app/          # find    — read-only, the bare-pattern shorthand
rwr check <rule> app/       # preview — what would change; never writes
rwr rewrite <rule> app/     # apply   — writes to disk
```

Writing always requires typing `rewrite`, so the terse form can never surprise
you. Trailing arguments are paths, rg-style.

**Always run with `-j`.** In text mode the matches and the per-file counts go to
**stdout** and everything rwr could *not* account for goes to **stderr** — the
residue report, the unparsed and unreadable file lists, the suppression audit and
the `read … as` line. Capture stdout alone and you read `rewrote 3 site(s)`,
exit 0, and never learn that four sites need a human. `-j` puts all of it in one
document on stdout. `-J` is that same document on a single line, for every verb;
there is no event stream and no terminator record.

The document is one shape across the verbs:

```
{schema, rwr_version, residue?, template_residue, templates_skipped,
 unparsed, unreadable, suppressed, stale_suppressions, unknown_suppressions,
 malformed_directives, template_directives?}
  + {matches, interpreted, languages, not_searched, not_computed}   on find
  + {changed, findings}      on check and rewrite
  + {refused}                on every verb
```

Current `schema` is `9`: `refused` lists `{file, line?, reason}` for every file
rwr declined -- read it whenever the exit is 5. `check`/`rewrite` carry
`languages`, `not_searched` and `not_computed` too, and `findings` rows carry
`lang`. A finding from a rule marked `review:` also carries `review`, the
sentence saying what makes it real: check that before acting, since such
findings are worth a look rather than wrong on sight and do not fail `check`.

**`find` searches Python too (experimental).** `.py`/`.pyi` files are parsed by
extension; every match row carries `lang`. `not_searched` counts files of a
language the pattern is not valid in; on `find`, `not_computed` lists what
Python does not compute (residue) -- a Python-only `find` leaves `residue` out,
and a mixed one lists Ruby's alone, so never read it as covering Python. `f(*_)` is any call in both languages; in Python, naming a
keyword or adding `**$K` makes `*` positional only. A Python pattern is one
expression or one simple statement (`return None`, `$V = None`, an import),
matched field for field at any depth; a compound statement (`def`, `if`, `try`)
searches Ruby only, and exits 3 under `--lang python`. `--lang ruby|python`
restricts a run.

**Python `check`/`rewrite` (experimental).** An inline `rwr check '<pattern>' -r
'<template>'` runs on each language where both parse; `not_searched` names the
other's files. A rule file runs on Python only with `lang: python` -- a rule
without it is Ruby and never touches `.py`. Python rules take `match:`,
`rewrite:` (one expression; no deletion), `where:` `name:`/`name_not:`/`prefix:`/`value:`
(Python literals), `scope:` `last_link:`, `tests:`, `unsafe:`, `review:`; Ruby-semantic keys (`type:`, other `scope:` keys,
`is:`, `method:` ...) exit 3. A refusal (exit 5) is the tool working: it
refuses keyword arguments matched out of order, a comment the template would
drop, and quotes or newlines inside an f-string. In a mixed tree, an inline
template Python cannot write (a deletion, a Ruby-only form) refuses each Python
file holding a match (exit 5, `refused`) while the Ruby half is still written.
`# rwr:ignore` reads the same in Python. In either language a template that ends
in a comment exits 3: it would comment out the rest of each site's line.

What each blind-spot field means:

| Field | Means | What to do |
|---|---|---|
| `residue` | read, but could not be tied to the method | triage each by its `context` |
| `unparsed` | a Ruby file with a syntax error | fix the file and rerun; the run never saw it |
| `unreadable` | a file rwr could not open | fix permissions and rerun; the run never saw it |
| `templates_skipped`, `template_residue` | a template rwr cannot parse (Haml, Slim, ERB that does not stitch): no rule searched it; a rename text-searches it | check by hand — grep-grade evidence |
| `stale_suppressions` | rwr ran that rule and it fired nowhere | delete the comment |
| `unknown_suppressions` | rwr never ran that rule — the id is wrong | the finding is probably still live; fix the id, which `did_you_mean` often names |
| `template_directives` | a `rwr:ignore` in a template outside an ERB comment, or in one rwr does not parse | it suppressed nothing; write it as `<%# rwr:ignore <rule-id> %>` in a parsed ERB template |

`unparsed` and `unreadable` are the same blind spot with opposite fixes. Neither
changes the exit code: eighty matches plus one unreadable vendored file is a
successful run with a gap declared in it.

**`residue` is Ruby only, and needs a definition to anchor on.** A `find` that
names a method computes it, and so does a `check`/`rewrite` that renames or
deletes a definition (a designator, or a `def` pattern). A rule that rewrites
only call sites (`$R.display_name` -> `$R.full_name`) does not look, and neither
does any Python run -- Python `check`/`rewrite` do not list it in `not_computed`
either. For a Ruby rename use the designator; for a Python one, `rg -w` the old
name afterwards for the `def`, strings, comments and `getattr` names.

**`residue` has three states.** Present with entries: these need a human. Present
and empty: rwr looked and found nothing left over. **Absent**: rwr did not look.
That is right for a `return nil` rule, which has no leftovers by construction,
and wrong to read as "complete" for a call-site or Python rename.

## Finding

```sh
rwr 'Account.find($ID)' -j
rwr '$R.select { |$X| $B }.first' app/services -j
```

Patterns are Ruby source with metavariables:

| Form | Means |
|---|---|
| `$NAME` | capture one node |
| `*$NAME` | capture a run of nodes (`foo($A, *$REST)`); `**$NAME` inside a hash |
| `_` | match one node, don't capture |
| `*_` | match a run, don't capture |
| bare `*`, `**`, `&` | a run, the other hash entries, a block-pass argument; `rewrite:` forwards what each matched |

All are valid Ruby, so a pattern stays copy-pasteable from real code.

A bare sigil is Ruby's anonymous forwarding: `match: '$S.to_return(status: 200, **)'`
with `rewrite: '$S.to_return(**)'` drops one key and keeps the rest in place.
One of each per pattern (name the others), and one in `rewrite:` needs its
counterpart in `match:` (exit 3 otherwise). In parameters, `*` is any positional
run, `**` any keyword run, `&` the block parameter or none; keywords match by
name, `legacy:` only required, `legacy: _` only optional; likewise `$A` is only a
required positional parameter and `$A = _` only an optional one. A `def` pattern needs a
body: `def fetch(*, legacy:, **) = _` matches any body, endless or not, and
rewriting it to `def fetch(*, **) = _` deletes just that parameter.

Hash entries and keyword arguments match by key in any order; `**$REST` takes
whatever else is there. Order still counts for positional arguments, arrays, a
hash pattern with two rests, and a source hash holding `**opts` or a repeated
key (a single-rest pattern does not match there at all). A rewrite never moves
an entry: kept entries are edited where they stand and dropped ones deleted, and
a template that adds or reorders entries on an out-of-order site is refused.

**`.` matches only `.`, and `&.` only `&.`.** They differ on nil, so a rule that
means both is two rules in one file, one per operator (`$R.foo` and `$R&.foo`).
A method designator (`Account#foo`) already reaches both.

**`$A` takes a splat** (`*xs`, and in Ruby `**opts` or `key: 1`), so `f($A)`
reaches every call. A template may write it back only where it spreads: a call
argument or an array/list element, and Ruby's `**opts`/`key: 1` only as a call's
last argument. Anywhere else (`x = $A`, `$A + 1`, a hash value) the file is
refused at exit 5, naming the capture in `refused`. `yield`, `next`, `break` and
`redo` are valid in a pattern and a template.

## Finding a *method*, not a shape

"Where is this method called" is a different question from "where does this shape
appear", and it has its own spelling: Ruby's method notation.

```sh
rwr find 'Account#display_name' app/     # the instance method
rwr find 'Account.display_name' app/     # the class method — different method
rwr find '#display_name' app/            # the method on any class
```

This is receiver narrowing, read-only. It reports the definition in all three
spellings, explicit-receiver calls narrowed by class *and* subclasses,
`send`/`try` with a literal name, the `attr_*` and visibility macros,
`define_method`/`alias_method`, and implicit-self calls inside the class — and
leaves `Company#display_name` and `Account.display_name` alone, because those are
different methods. A call whose receiver it cannot resolve is reported as residue
rather than claimed as a match.

**A macro belongs to the body it sits in.** `attr_accessor :display_name` in the
class body configures `Account#display_name`; the identical line inside
`class << self` configures `Account.display_name`. Same bytes, different method,
and each designator reaches only its own.

**An `attr_accessor` rename carries its writer calls and operator assignments**
(`w.label = 1`, `self.label += 1`, `w.label ||= x`). Where only the reader moves
(a hand-written `def label=`), an operator assignment is refused at its line,
exit 5, and nothing is written: spell the site out (`self.label = label + 1`),
then rerun.

**An `attr_*` rename carries its instance variable.** `@label` moves in the
instance methods of the class, its subclasses and a concern only they include;
a hand-written `def label` leaves `@label` alone. It refuses (exit 5, nothing
written) when `@caption` is already in use, when `@label` is an
assignment target (`@label, @x = ...`, `rescue => @label`: assign it on its own
line and rerun), or when an ancestor or a shared
module uses `@label`. A `@label` in a class-body block (`before_save { }`,
`define_method`) or `instance_eval` comes back as `instance_variable` residue;
check whether that block runs on an instance.

**An unqualified class name is resolved against the classes the run can see.** It
means the class of exactly that name if there is one, and otherwise the single
class whose qualified name ends with it — so `Account#display_name` finds
`Billing::Account` in a codebase that has only that one. Where several classes
share a last segment and none is top-level, it means *none of them*: choosing
between `ActiveSupport::LogSubscriber` and `ActionView::LogSubscriber` would be a
rename applied to the wrong class. Write the qualified name to say which you
meant — `rwr find 'ActiveSupport::LogSubscriber#logger' .`.

That case looks exactly like a method that isn't there: zero sites, exit 1,
nothing said about the ambiguity. **When a designator you expected to hit comes
back empty, qualify it before reporting that the method does not exist.**

**Operator and writer methods are refused, at exit 5 from all three verbs.**
`Account#==`, `User#name=`, `Account#[]`. Renaming them is not supported yet;
rwr names the method and stops rather than reading `Account#==` as a pattern,
where `#` opens a comment and it would silently have meant the bare constant
`Account`. A plain pattern still finds the definition —
`rwr find 'def ==(*$A); $B; end' app/` — but it is a shape match with no receiver
narrowing and no residue account, so the call sites are yours to chase.

Exit 0 when there are sites, 1 when there are none — find's usual polarity.
Residue does not make it 0: an occurrence rwr could not tie to *this* method is
not a site of it. `-j` carries the full document, `interpreted` included: that
object names the reading rwr took, and is worth checking when the answer
surprises you.

**A pattern is Ruby, so `#` starts a comment.** That is why the notation exists:
without it `Account#display_name` would parse as the constant `Account` followed
by a comment. Going the other way, the two-part form always means the method, so
write `Account.display_name()` when you want the literal call shape and nothing
else.

The same notation works wherever a rule is named, and means the same sites:

```sh
rwr check 'Account#display_name' app/                    # same, enforcement polarity
rwr rewrite 'Account#display_name' -r full_name app/     # the whole rename, no YAML
```

## Renaming a method

The common case has a one-line spelling, in Ruby's own notation:

```yaml
# rename.yml
method: Account#display_name    # `#` instance, `.` class — they are different methods
rename: full_name
```

```sh
rwr check rename.yml app/      # read the site counts and the residue report
rwr rewrite rename.yml app/    # then apply
```

A file is worth it when the rename needs `where:` or fixtures. For a plain one,
`rwr rewrite 'Account#display_name' -r full_name app/` expands to the same rule
set with nothing to save. Naming a method with no new name for it refuses
(exit 5) rather than reporting its sites and exiting 0 having written nothing.

Two commands, not one chained with `&&`: `check` exits **1** when there is work
to do, so `check && rewrite` would apply the rename only when there was nothing
to rename. The polarity is deliberate — it is what makes `check` usable as a
gate — and it is the opposite of what a shell pipeline reads like.

The `method:` line expands to the whole rename: the definition, subclass
overrides, explicit-receiver calls, and implicit-self calls inside the class. It
leaves `Company#display_name` and `Account.display_name` alone, because those
are different methods — the receiver narrowing no other Ruby structural tool
does.

**Read the residue report.** Anything it could not account for — a symbol
reaching `delegate`, a `send("display_name")`, a call whose receiver it could not
resolve, a doc comment still naming the old method — is listed with its file,
line, and classification. Those are the sites that will break or go stale, and
handling them is part of finishing the rename. In text mode it is on **stderr**;
under `-j` it is the `residue` array. Either way, read it before telling anyone
the rename is done.

**Unresolved `call` residue is finished with a plain rule** -- only once you have
read each site and it really is the renamed class. `.` and `&.` are separate
patterns, so the rule is a two-item list, scoped to the files the residue names:

```yaml
- match:   $R.display_name
  rewrite: $R.full_name
- match:   $R&.display_name
  rewrite: $R&.full_name
```

It reaches ERB views too. It has no receiver narrowing, so never run it
repo-wide on a common name. Where the receivers can be typed, a Sorbet
`sig { params(account: Account) }` lets the designator resolve and move them
itself.

**A rename has a prose half, and rwr reports it but never rewrites it.** The
places a parser must ignore are exactly where a public method documents itself:
its doc comment, its spec descriptions, and the error message it raises at its
own caller. Those come back as `comment` and `prose`, and on a well-documented
method they can outnumber the code sites. `prose` is a mention inside a longer
string or a regexp — `raise ArgumentError, "display_name needs a Router"`,
`/display_name/` — as against `string`, which is a string that *is* the name and
may be a live dispatch.

**The class you name sets how far prose and comments are searched.** Both are
kept inside that class, its contributors and its subclasses — unscoped, renaming
a name as ordinary as `name` would report every sentence in the repository
containing the word. So `Account#display_name` reports the error message *inside*
`Account` and not a spec description outside it. Calls are not scoped this way; a
call is a reach wherever it lives.

The classless form has no class to scope by, which makes it the wide net:

```sh
rwr find '#display_name'          # every mention, spec descriptions included
```

If you want every stale mention of a name across a repo, that is the command —
not the class-scoped one.

## Applying the built-in rules

The pack is compiled into the binary and works from any directory:

```sh
rwr check all app/                 # every safe rule, read-only
rwr check performance app/         # one family
rwr check style/return-nil app/    # one rule
rwr rewrite all app/               # apply
```

Families are `style`, `performance` and `rspec`, plus the opt-in `slop`
(review lints for shapes generated code leaves behind), which `all` leaves
out and names; run it as `rwr check slop app/`. Its findings carry `review`:
check what it says before calling one a bug. `webmock` (needs webmock >=
3.19) is opt-in too: it tidies WebMock stubs, `rwr check webmock spec/`. Its
safe rules change no response; read each `--unsafe` reason against the code
under test before passing the flag. A real path wins over a
built-in name, so your own rules directory is selected the same way — a pack
*is* a directory.

`rspec` is the one family whose name is also a scope. A rule constrains the
tree, never the path, so point it at the specs: `rwr check rspec spec/`.

**Rules that can change behaviour are held back** and the run says which and
why. Pass `--unsafe` to include them; when one fires, its caveat prints next to
the counts. Don't pass `--unsafe` blind — read the reasons first, and prefer
narrowing the rule with a receiver type.

## Writing a rule

A rule is a YAML file. `match` and `rewrite` are Ruby with metavariables;
`where` adds what syntax cannot say.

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

`where:` predicates:

| Key | Constrains |
|---|---|
| `name: [a, b]` | the capture is one of these identifiers |
| `name_not: [a, b]` | the capture is none of these — narrow a rule that over-matches |
| `type: Klass` | the receiver resolves to that class (conservative — unresolved never matches) |
| `type_not: [A, B]` | the receiver **resolves, and to none of these** — unresolved fails it |
| `kind: instance\|class` | which method table `type:` means |
| `subclasses: true` | admit descendants of `type:` |
| `same_name_as: $V` | two captures name the same identifier, across node kinds |
| `is: constant\|symbol\|string\|integer\|array\|hash` | the capture's node kind |
| `length: N` | a string/symbol literal's content, in characters |
| `value: [200, '"200"']` | the capture is one of these literals, each written as Ruby |
| `prefix: [our_pkg., 'our_pkg:']` | a string literal without interpolation whose value (escapes decoded, `"a" "b"` joined) starts with one of these; f-strings, interpolation, symbols, bytes never match |

`type:` resolves a receiver from a constructor (`Widget.new.foo`), a local or
ivar assigned from one, a constant, `self`, and — where the repo has Sorbet
signatures — whatever `sig { returns(X) }` says, plus the parameter types a
`sig { params(x: X) }` gives the body it describes. A receiver it cannot resolve
does **not** match, so `type:` only ever narrows; the misses show up as residue.
A signature's type is read where the signature sits, like any other constant:
`returns(Helpers::Thing)` is `Helpers::Thing`, and a bare `returns(Thing)` inside
`module App` is `App::Thing` when there is one. A block parameter shadows the
name it reuses, so a `sig`-typed argument stops applying inside `each { |x| … }`.

`type_not:` is **not** the mirror of `name_not:`. `name_not:` passes when the
capture has no identifier at all; a type exclusion that passed on an unresolved
receiver would widen instead of narrow, letting every receiver rwr cannot see
past a guard written to stop it. So unresolved *fails* an exclusion. Descent is
always honoured with no flag — "not an `ActiveRecord::Base`" means not an
`Account` either. Note `T::Boolean` resolves by its constant path's last segment,
so excluding a boolean means `[TrueClass, FalseClass, Boolean]`.

**When a `type:`/`type_not:` rule matches nothing, run `-e` before editing the
rule.** It separates the two failures, and they have opposite fixes:

```
$X bound `flag`    -- resolved to Boolean, excluded by `type_not: [...]`
$X bound `account` -- receiver did not resolve; `type_not: [...]` needs a receiver rwr can resolve
```

The first is the constraint working. The second is a gap in what rwr can see —
closed by writing a signature, not by loosening the rule. A repo with no
signatures at all resolves almost nothing, and such a rule correctly rewrites
nothing.

`*$ITEMS` captures a *run* of elements, and a suffix reorders it in the template
— `.sort`, `.uniq`, `.reverse`, and nothing else:

```yaml
match: $C = [*$ITEMS]
where:
  $C: { is: constant }
rewrite: $C = [*$ITEMS.sort]        # PERMS = [:zebra, :apple] -> [:apple, :zebra]
```

An unrecognised suffix is **refused**, never emitted as text — `*$ITEMS.srot`
would otherwise write `items.srot` into the source and parse fine. Comments
travel with the element on their line; one that could describe either neighbour
refuses rather than guessing.

And `scope:` constrains the match as a whole — `inside: Account`,
`singleton: true`, `subclasses: true`, and `last_link: true` (nothing is called on
the match: no `.`, `&.`, `::` or `[` follows it; `false` for the reverse).

A file may hold one rule or a list; a list applies in order, each rule seeing
the last one's output. Point `rwr` at a directory to run all of them.

There are **no per-rule options** — a rule is four lines of YAML, so the rule
*is* the option. Want the opposite direction? Copy the file and swap `match`
with `rewrite`.

## Pinning a rule with fixtures

A rule can carry its own tests, so an rwr upgrade cannot quietly change what it
does to real code:

```yaml
match: $R.$SEL { |$P| $B }.first
where:
  $SEL: { name: [select, find_all] }
rewrite: $R.detect { |$P| $B }
tests:
  - input: "a = xs.select { |x| x.ok? }.first\n"
    output: "a = xs.detect { |x| x.ok? }\n"
  - input: "a = xs.select { |x| x.ok? }.last\n"
    unchanged: true          # the negative case
```

```sh
rwr test rule.yml       # exits 1 with a diff on a failure
rwr test my-rules/ -j   # a directory, for CI
```

A rule with no `rewrite:` asserts `finds: N` instead of `output:`. A rule that
moves a *name* can also assert `residue: N` — how many occurrences it should be
unable to account for. That is the half of a rename that decides whether the
change is safe to ship, and without it a fixture pins only the easy half. A case
may assert several of these at once; all of them are checked. **Write a case
when you write a rule** — and write the expectation from what the rule is *for*,
never by pasting what it currently produces, which records bugs as expectations.

`output:` is compared byte for byte, the trailing newline included. The snippet is
evaluated as a whole file, so a rule needing a class or a `type:` receiver writes
that into its own input (`a = Account.new` then `a.foo`).

Refused rather than run: a case that asserts nothing, `output:` with
`unchanged:`, and `finds:` on a rule that rewrites. A snippet that does not parse
**fails** — it would otherwise pass every negative assertion vacuously.

## Scoping to a change

For a pre-commit hook or a pull-request gate, restrict the run to lines the
change touched — otherwise a rule with two thousand pre-existing sites fails a
change that added three:

```sh
rwr check all --diff                # uncommitted work, untracked files included
rwr check all --since main          # what this branch introduces (main...HEAD)
rwr check all --since main --diff   # both: merge base against the working tree
rwr check all app/x.rb:3-15         # those lines, named directly
```

`--diff` takes **no value** — `--diff main` reads `main` as a path. Use `--since`
for a revision. In CI that is `--since "origin/$GITHUB_BASE_REF"`, which is more correct
than the default branch for a PR targeting a release branch.

`--since main` alone is commit-to-commit, so your uncommitted work sits outside
it; add `--diff` to include the working tree.

`PATH:N` and `PATH:N-M` are the `file:line` rwr itself prints, so an output line
pastes back in. Every path must name lines or none may, and they cannot be
combined with `--diff`/`--since`: two answers to which lines to check is a usage
error at **exit 2**, not a precedence rule. (Exit 2 is a malformed command — fix
the arguments and rerun. It is not exit 5, which means rwr understood you and
declined to guess.)

Works with `find`, `check` and `rewrite`.

## Accepting a finding you are not going to fix

```ruby
sleep 0.1  # rwr:ignore style/no-sleep

# rwr:ignore style/no-sleep, performance/detect
def wait_for_worker
  sleep 0.1        # covered — the directive takes the whole method
end
```

Trailing on a line, or leading above one. It covers the **outermost node
starting on the attached line**, so above a `def` it means the method. There is
no `disable`/`enable` block form — a forgotten terminator would silently
suppress the rest of a file.

Rule ids are required: a bare `# rwr:ignore` is reported as malformed and
suppresses nothing. A reason may follow `--`:
`# rwr:ignore style/no-sleep -- flaky in CI, see PIE-4`. `style/no-sleep` is a rule of your own, not one the pack ships — a directive names whatever rule id fired. `rewrite` honours directives exactly as `check` does.

Where a broad directive and a narrow one both cover a finding, the **narrower**
one accepts it and the broader is reported stale.

**A rename cannot be accepted in part.** A rename is one edit across a
definition and every call site, so a directive on either end would leave the
other calling a method that no longer exists. `check` and `rewrite` both refuse
the whole run at **exit 5**, writing nothing, and name the directive. Delete it
to rename every site; or, if that site means a different method of the same
name, name the class it belongs to instead. Rules that move no definition —
`style/return-nil` and the like — and `find`, which writes nothing, are
unaffected.

**In ERB, a directive covers a line, not a statement.** Written in a comment tag
(`<%# rwr:ignore <rule-id> %>`) or a Ruby comment inside a tag, it covers
findings starting on its own line when the line holds anything else, and
otherwise on the next line of code (comment-only lines skipped, a blank line
stops it). Haml and Slim are not parsed, so they raise no findings; a directive
there, in an HTML comment, or in ERB that does not stitch is reported under
`template_directives` and suppresses nothing.

**A scope bounds the audit.** Under `--diff`, `--since` or `file:line`, a
directive outside the scope is neither counted as accepted nor reported stale,
so the acceptance number is the change's rather than the whole file's.

**The id to write is the one the run prints.** A rule file's id is its stem
(`rename.yml` → `rename`), a rule in a pack is its path (`style/return-nil`), and
a designator on the command line is itself (`Account#display_name`) — that form
is for `find`, since a rename refuses. So the same rename suppresses under a
different id depending on which form ran it. If unsure, run it and read the id
out of `-j`.

Every run says how many findings were accepted, which directives have nothing
left to accept (`stale_suppressions` — delete the comment), and which name a rule
it never ran (`unknown_suppressions` — the finding is still live). Neither fails
the build; both are always printed.

**Before reaching for it, ask which of these you mean** — they are not
interchangeable:

| You believe | Use |
|---|---|
| The finding is wrong; the rule over-matches | a `where:` predicate — `name_not:`, `type:` |
| Code this change touched must be clean | `--diff` / `--since` |
| This one site is a deliberate exception | `# rwr:ignore` |

Narrow before you suppress. If you would have to explain why the finding is
*wrong*, fix the rule instead — a suppression records debt, and recording debt
that is not debt leaves the rule broken for the next repo.

## Safety signals to actually read

**All of these are on stderr.** They are absent from a stdout-only capture and
from the exit code. Run with `-j`, or capture both streams.

**`warning: rewrote receivers of N different classes`.** `Account#display_name`
and `Company#display_name` are different methods. The rule renamed both. Add a
`type:` constraint unless that was really meant.

**`N rule(s) held back as unsafe`.** Those rewrites can change behaviour. `-e`
prints why for each; `--unsafe` runs them anyway. Read the reasons before
passing it.

**`N occurrence(s) in N template file(s) that could not be parsed, found by text
search instead`.** ERB is parsed like Ruby, so a rename reaches inside a view and
every rule's findings include its templates. Haml and Slim are not: a rename
text-searches them and reports them as their own, weaker class. Treat anything in that
block as a lead to check by hand, not a fact.

**`rwr: N rule(s) declare a Ruby version and none was detected; pass --ruby X.Y
or add a .ruby-version, -e for which`.** Common on `check all` in a repo without
a `.ruby-version` — a gem, a script directory, a fresh checkout. Rules whose
output needs a newer Ruby are held back rather than assumed safe, so the run is
quietly doing less than you asked. Pass `--ruby 3.3` (or whatever the project
targets) and rerun; `{foo:}` is a syntax error before 3.1 and nothing downstream
would catch it.

**`rwr: N rwr:ignore rule id(s) name a rule this run does not have`.** The
comment suppressed nothing and the finding it meant to accept is still live —
different from a *stale* directive, where the rule ran and fired nowhere. The
message names the id you probably meant when it differs only by namespace, case
or separator.

## Deleting

```sh
rwr rewrite 'def legacy_total(*$A); $B; end' -d
```

Removes the definition *and* the doc comment above it, plus one of the blank
lines that separated it, so the survivors keep their spacing. `-r ''` means the
same thing. A match that does not occupy whole lines of its own is refused —
deleting `a.name` out of `x = a.name` would leave `x = ` and swallow the line
below.

**Write the parameter list as `(*$A)`.** A pattern matches arity exactly:
`def legacy_total($A)` matches only the one-parameter version and
`def legacy_total` only the zero-parameter one. `*$A` captures a run, so it
covers every arity.

Get it wrong and the failure is silent by design. The method comes back as one
`definition` residue row, the file keeps every byte, and the run exits **0** —
because `rewrite` never exits 1, a deletion that deleted nothing and one that
worked have the same status. **Check the file changed, or run `check` first and
look for `would rewrite N site(s)`; never conclude from the exit code alone.**

## Rules that only report

A rule with no `rewrite:` is a **finding**: it prints its matches with its
`description` and proposes no edit, and still exits 1 so a gate can act on it.
Use it for shapes where the right answer depends on something rwr cannot see.
Marked `review:` (the value says what makes a finding real), its findings are
worth a look rather than wrong, print in their own block, and do not fail
`check`; it cannot also have `rewrite:`.

`contains:` puts a whole sub-pattern inside a constraint, with shared
metavariables required to refer to the same thing:

```yaml
match: $R.each { |$X| $B }
where:
  $B: { contains: $X.$ASSOC.$FIELD }
```

Inside `{ ... }`, a comma, brace or bracket belongs to YAML — quote such a
pattern or use indented keys. rwr refuses loudly rather than running a rule that
silently matches nothing.

## Reporting into a pull request

```sh
script/pr-suggest.sh 2                                   # this repo
script/pr-suggest.sh https://github.com/dpep/rwr/pull/2  # any repo, by URL
```

The script builds a review from `rwr check -j`: an applicable ` ```suggestion `
block where a rule knows the fix, a plain comment where it does not, posted
through the ordinary reviews API. Inline and scoped to the diff, because a
review is about what this change introduced — the full account of a rename
stays in the terminal and in `-j`.

The workflow needs `fetch-depth: 0` (a shallow clone has no base branch to diff
against) and `pull-requests: write`. rwr emits no SARIF: nothing it finds is a
vulnerability, and Code Scanning files it as one. See `docs/github-actions.md`.

## Exit codes

| Code | Means |
|---|---|
| 0 | matched (`find`) / nothing to change (`check`) / applied (`rewrite`) |
| 1 | no match (`find`) / there is work to do (`check`) |
| 2 | usage error |
| 3 | the pattern or rule is wrong — including an unknown field, a constraint on a capture the pattern never binds, or a template metavariable that was never captured. Also a run that searched nothing in scope (a Ruby rule pack or `Account#name` over Python files only; under `--diff`/`--since`, a change that only missed the pack's language exits clean); `not_searched` says which files and why |
| 4 | retryable — an edit sat inside a wider one; **run again** |
| 5 | refused — rwr declined to guess. All three verbs. Per file: a refused file keeps its bytes and is listed in `refused`, and every other file is still written. A rename refused anywhere writes nothing |

`check` inverts polarity deliberately so a clean tree does not block a commit,
which is what makes it usable in a pre-commit hook or CI.

**`rewrite` never exits 1.** Having applied whatever there was to apply is
success, so a rewrite that matched nothing and one that changed a thousand files
both exit 0; falling short is 4 or 5. Never report a rewrite as done on the exit
code alone — read the counts, or the diff.

Distinguish **2** from **5**: 2 is a malformed command, so fix the arguments and
rerun. 5 is rwr understanding you and declining to guess, so rerunning the same
command changes nothing — read the message and ask a different question.

**Exit 4 means run the same command again.** Two redundant pairs in one hash, or
nested matches, need more than one pass; rwr reports the remainder rather than
looping internally, because a rule like `foo($A)` → `foo(bar($A))` would never
converge if it did.

## Notes

- `--profile` reports where the time went, as a phase table on stderr, with the
  file counts each phase handled — on a pattern search the scan row breaks out
  `parsed` / `skipped` / `unparsed` / `unreadable`, so it doubles as a check on
  how much of the tree the run actually read. A whole Rails app is ~1.5s.
  `RWR_PROFILE=1` in the environment does the same, for a command you cannot add
  a flag to.
- Generated and vendored code is skipped; `--include-vendored` overrides.
- Ruby means more than `.rb`: `.rake`, `.ru`, `.gemspec`, `.jbuilder`,
  `Rakefile`, `Gemfile` and friends are searched too.
- `-e/--explain` says which constraint declined a candidate. Point it at one
  site while writing a rule: `rwr check r.yml app/x.rb:42 -e` prints the capture,
  what it bound, and what the constraint wanted. Under `-j` it is a `rejections`
  array. A `type:` miss distinguishes "resolved to the wrong class" from
  "receiver did not resolve at all" — the second may not be fixable by changing
  the rule, since narrowing is conservative by design.
- One generated Ruby expression of more than about 200,000 terms (`a + b + c + …`)
  can overflow the stack and abort the run with no report. If a run dies that
  way, leave such files out of the paths you pass.
- rwr does **not** format. Indentation, alignment and trailing commas are
  presentation; it only repairs layout it disturbed itself.

## Installing / updating the binary

If `rwr` isn't on PATH, install it, then retry:

```sh
cargo install rwr        # needs the Rust toolchain; no Homebrew formula yet
```

Re-run the same line to update. Nothing else to do afterwards — there is no
index, cache, or config to set up, and the rule pack is compiled into the
binary.

**If rwr rejects something this skill describes** — `check all`, `--unsafe`,
an `is:`/`length:` constraint — the installed binary predates the skill rather
than lacking the feature. Check `rwr --version`, update, and retry before
concluding the tool can't do it.

Shell completions, for a human at a terminal: `rwr --completions` (uses
`$SHELL`) or `rwr --completions zsh`.

Source and issues: <https://github.com/dpep/rwr>.
