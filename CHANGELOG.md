# Changelog

## 0.8.0 — 2026-12-15

rwr reads Python now (experimental), searches ERB templates the way it searches `.rb` files, and
checks every Ruby rewrite against the whole file before writing it.

### What to do when you upgrade

- **JSON consumers: the report schema is 9** (0.7.0 was 6). Every verb's document carries
  `refused`: `{file, line?, reason}` for each file rwr declined. Read it whenever the exit is 5.
  Documents also carry `languages`, `not_searched` and `not_computed`, and `find` and `findings`
  rows carry `lang`. A finding from a `review:` rule carries `review`. `rwr test` can report the
  failure kind `invalid_python`. A repository with no Python files gets the results it got before.
- **Exit 5 means some files were refused, not that nothing was written.** A refused file keeps
  its bytes and is listed under `refused`; every other file is still written. A rename is the exception: one refused file or
  directive refuses the whole rename, and nothing is written.
- **Some runs exit differently.** A run that searches nothing in scope exits 3 under every
  verb: a Ruby rule pack over Python files only, or `Account#name` over Python files only. Under
  `--diff`/`--since`, a change that touches only the other language still exits clean. An inline
  Ruby template that does not parse is exit 3, reported once. A rule whose Ruby template ends in a
  comment is refused at load, exit 3: spliced mid-line, the comment swallows the rest of the line.
  A Ruby or ERB rewrite that would change the code beside its site is refused, exit 5.
- **`$X.foo` no longer matches `a&.foo`.** A pattern's `.` matches only `.`, and `&.` only `&.`
  (D143). A rule that means both is two rules in one file, one per operator; see
  [`.` and `&.`](docs/writing-rules.md#-and-). Method designators write both, so renames reach `&.`
  call sites as before. In the shipped pack, `performance/pluck` no longer reports `x&.map(&:col)`.
- **Opt-in families do not run under `all`.** `rwr check all` names them and leaves them out; run
  one by name: `slop` and `webmock`. `-j`/`-J` list the ones left out under `opt_in_skipped`.
- **`performance/possible-n-plus-one` no longer fails `check`.** It is a `review:` rule: it runs
  without `--unsafe` and its findings print as worth a look. A CI gate that relied on it needs
  another signal, such as the `review` field in `-j`.
- **Expect new sites in views.** Every rule now runs over parsed ERB templates, layouts and partials
  that `yield` now parse, and a Ruby directory named `log` or `tmp` below the repository root is
  searched.

### Python (experimental)

- **`find` searches `.py` and `.pyi` files** alongside Ruby, parsed by extension, with the same
  placeholders plus `**$NAME` for a call's remaining keyword arguments. A pattern valid in only one
  language searches that one and counts the other's files under `not_searched`. `--lang ruby|python`
  restricts a run. A pattern is one expression or one simple statement (`return None`,
  `$V = None`); compound statements are refused. See
  [Getting started](docs/getting-started.md#python-experimental).
- **`check` and `rewrite` run Python rules.** A rule file says `lang: python`; without it a rule is
  Ruby and never touches a `.py` file. An inline `-r` runs on each language where pattern and
  template are both valid. Where a template cannot be written in Python (a deletion, a Ruby-only
  form), each Python file holding a match is refused, exit 5, and the Ruby half is still written.
  A template is one expression or one simple statement; a statement template replaces a whole
  statement, and where an expression match is only part of one the file is refused, exit 5. Keys
  that read Ruby semantics are refused at load. A rewrite keeps
  each capture's own text, adds parentheses only where the result would bind differently, and
  refuses rather than drop a comment, reorder keyword arguments or change an f-string's `{expr=}`.
  See [Python rules](docs/writing-rules.md#python-rules-experimental).
- **`# rwr:ignore` reads as in Ruby.** Above a decorated `def` or `class` it covers the whole
  definition; trailing an `if x:` header it covers the block. See
  [In Python](docs/suppressing.md#in-python).
- **Not built for Python yet: residue.** A `find` over Python says so in `not_computed`.

### ERB templates

- **Every rule runs over parsed templates**, a `review:` rule and a method designator under `find`
  included, at the template's own line and bytes. A bare `find` pattern searches them structurally.
- **A template rewrite is verified like a `.rb` rewrite.** One that would change the code beside its
  site is refused, exit 5, and the template keeps its bytes. A template refused during a rename
  refuses the whole rename.
- **`--diff` and `--since` scope templates by line**, as they scope `.rb` files; a write past the
  scope is listed in `wrote_beyond_scope`.
- **Layouts and partials that `yield` are read.** A template parses as the method body ActionView
  compiles it into.
- **`# rwr:ignore` works in ERB, scoped to a line.** Write `<%# rwr:ignore <rule-id> %>` or a Ruby
  comment inside a tag. Haml, Slim and HTML comments honour none and are reported under
  `template_directives`. See [In ERB templates](docs/suppressing.md#in-erb-templates).
- **`templates_skipped` counts every template no rule could read** (Haml, Slim, ERB whose tags do
  not stitch into Ruby), under every rule.

### Rules and patterns

- **`review:` marks a lint worth a look, not necessarily wrong.** Its value says what makes a
  finding real; such findings print in their own block and do not make `check` exit 1. A rule
  cannot have both `review:` and `rewrite:`. See
  [Rules that only report](docs/writing-rules.md#rules-that-only-report).
- **`slop`, an opt-in family.** Its one rule, `slop/swallowed-rescue`, flags a broad rescue
  returning nil around a single no-argument call, where a misspelt method goes silent. See
  [the rule pack](rules/README.md#opt-in-families-slop).
- **`scope: { last_link: true }` matches only where nothing is called on the match**: no `.`,
  `&.` or `[` follows it. `false` means something is. It works in Ruby and Python rules. See
  [`last_link:`](docs/writing-rules.md#last_link).
- **`webmock`, an opt-in family for WebMock stubs (webmock >= 3.19).** Run it by name over your
  specs: `rwr check webmock spec/`. Without `--unsafe` it drops `status: 200` and `body: nil`, and
  turns a hand-encoded JSON literal with a lone Content-Type into `to_return_json`, without
  changing any response. With `--unsafe` it also drops `body: ""` and `headers: {}`, converts JSON
  stubs that set no Content-Type, deletes an all-default `to_return` at the end of a bare
  `stub_request(...)` chain, and deletes a bare `to_return` (which raises when a request hits it)
  at the end of a chain. Each unsafe rule says what it changes. See
  [the rule pack](rules/README.md#opt-in-families-webmock).
- **A capture that holds a splat is written only where it spreads.** `$A` takes `*xs` (and in Ruby
  `**opts` or `key: 1`), so `f($A)` reaches every call. A template that writes it elsewhere, such as
  `x = $A`, refuses the file and names the capture. See
  [A capture that holds a splat](docs/writing-rules.md#a-capture-that-holds-a-splat).
- **Patterns and templates can hold `yield`, `next`, `break` and `redo`.** A rewrite that writes one
  where Ruby rejects it, such as `yield` outside any method, is refused. In Python, so is a `yield`,
  `await`, `return`, `break` or `continue` written where CPython will not compile it, and a late or
  unknown `from __future__` import, `import *` below module level, an annotated `global` or
  `nonlocal` name, a write to `__debug__` or a repeated keyword argument.
- **`prefix:` matches a string by how it starts.** `$T: { prefix: [our_pkg., 'our_pkg:'] }`
  matches a string literal without interpolation whose value starts with one of those, in Ruby
  and Python rules alike. Interpolation and f-strings never match. See
  [`prefix:`](docs/writing-rules.md#prefix), which carries a copyable rule flagging
  `mock.patch("our_pkg.x")`.
- **Every Ruby rewrite must reparse to the original file with only its sites changed**, or the file
  is refused. A comment inside a template, with more template after it, is always written. See
  [Comments in a template](docs/writing-rules.md#comments-in-a-template).

### Fixes

- **A template that is the match's receiver keeps its layout.** `$S.with(*$W).done` rewritten to
  `$S.with(*$W)` re-rendered a multi-line `with(...)` onto one line; it is now left as written.
- **An `attr_*` rename carries its instance variable.** `attr_accessor :size` renamed to
  `:dimension` left `@size` behind, so `dimension` returned nil and `dimension=` wrote a variable
  nothing read, at exit 0 with nothing reported; `attr_reader` and `attr_writer` too. `@size` now
  moves wherever it is an instance's variable in the classes the rename covers. The rename is
  refused (exit 5) where `@dimension` is already in use (written, or named as `:@dimension` or
  `"@dimension"`, as `instance_variable_set` takes it), where `@size` is an assignment target
  (`@size, @n = ...`, `rescue => @size`), or where an ancestor or shared module also uses `@size`.
  Renaming a module's `attr_*`, or one in `class << self`, is refused wherever `@size` or
  `@dimension` is used where rwr cannot show it belongs to an unrelated object: a class that
  includes or extends the module by any route, a base class of one, the module itself under
  `extend self`, reflection on the class, or a block that rebinds `self` to something rwr cannot
  name. A `@size` in a class-body block or `instance_eval` is reported as `instance_variable`
  residue; one in a `Class.new(Widget) do` block, or a block sent to `Widget` from outside it,
  refuses the rename.
  A hand-written `def size` leaves `@size` alone. If you renamed an `attr_*` with 0.7.0, search
  the class and its subclasses for `@` followed by the old name.
- **`-j`/`-J` answer a run with no rule left to run.** When every rule was held back as unsafe,
  or the rule file was empty, they printed nothing. The document is now emitted, and
  `held_back` counts the rules held back on every run. An empty rule file says so on stderr.
- **A `class << self` `attr_accessor` rename carries its writer calls.** `Widget.size` renamed
  to `dimension` left `Widget.size = 3` and `self.size = 2` unrenamed and unreported, so loading
  the result raised NoMethodError; `Widget.size += 1` was residue. All three now move, as
  `w.size = 3` does for an instance `attr_accessor`. If you renamed one with 0.7.0, search for
  `.` and the old name followed by `=`.
- **An `attr_*` rename to a name ending in `?` or `!` is refused** (exit 5, nothing written).
  `-r 'big?'` wrote `attr_accessor :big?`, which raises NameError when the class loads, at exit
  0. A `def` renamed to such a name is renamed as before.
- **An `attr_accessor` rename reaches operator assignments.** `self.size += 1`, `w.size ||= 1` and
  `w&.size &&= x` were left calling the old name at exit 0, with nothing reported. A site whose
  receiver resolves is renamed; one whose receiver does not is residue. Where only the reader
  would move (a hand-written `def size=`), the rename is refused at that line, exit 5. If you
  renamed an `attr_accessor` with 0.7.0, search for the old name followed by an operator and `=`.
- **Deeply nested Ruby no longer crashes `find` or `rewrite`.** Nesting is searched up to Prism's
  own limit. One expression of more than about 200,000 terms can still overflow; see
  [Limits](docs/getting-started.md#limits).
- **A rule after one that rewrote a file scopes and reports by the file's own lines.** A site on a
  changed line could be skipped silently, and reports named the wrong line. A directive deleted
  along with its code is reported when stale.
- **A pattern spelling `begin`, `end`, `do` or `then` searches files that leave them unwritten**,
  such as a `def` body with a `rescue`.
- **A multi-line match's `text` leaves its comments out**, so a trailing comment no longer swallows
  the code after it.
- **`rwr test -j` answers in JSON when it stops early**, with the error under `error`.
- **`rwr check '<pattern>'` without `-r`** says it needs a template.
- **A stale `rwr:ignore` is reported in a `.rb` file no rule could match**, as it is in a template.
- **`<%-# note %>` reads as Erubi reads it**: a trim tag whose code is a Ruby comment. Its text
  no longer falls back to the text search or matches as code.
- **`-e` says why a template's candidate was declined**, as it does for a `.rb` file.
- **A rename refused for a directive claims no acceptance.** The directive's site is listed as
  refused, not also as accepted, and a site a directive accepts is no longer reported as residue.
- **`rwr test` reports a rule that does not load** before saying it declares no fixtures.
- **A typo in a file of several rules names the field and its line**, as in a one-rule file. It
  said only "invalid type: sequence, expected struct Rule".
- **`-e` on a run scoped to lines explains only those lines.** `rwr check RULE a.rb:3 -e` listed
  every declined candidate in the file, in text and in `-j`'s `rejections`.
- **A template that only adds or drops `&.`, or turns a `def` endless or back, is written.** It used
  to change nothing and exit 0. The template's operator is the one written, beside a rename too.
- **`rwr find ... | head` ends quietly** on SIGPIPE (shell status 141), as `cat` does, instead of
  panicking with exit 101.
- **A template match inside a rewritten range asks for a rerun**, exit 4, as in a `.rb` file. It
  exited 0 with the inner match unwritten.
- **A template's `changed` entry lists its `rules`**, and the per-rule tally counts template sites.
- **A rename no longer lists the template sites it rewrote as residue.**
- **A template rewrite whose text holds ERB tag syntax is refused**, exit 5. `-r 'bar($X, "%>")'`
  wrote a tag that closed inside the string, at exit 0.
- **An ERB tag takes one indicator, as Erubi does.** `<%=-x%>` outputs `-x`, `<% x =%>` runs `x`,
  and `<%%` is text through its `%>`. rwr read `<%=-widget.price%>` as `widget.price`, so a rewrite
  there could change precedence at exit 0, and writing a leading `-` after `<%=` was refused.
- **A template site a rule rewrote is not residue when its output keeps the name**, as in a `.rb`
  file.
- **`-d` deletes a tag's only statement**, leaving the tag empty. It was refused as an edit spanning
  two ERB tags.
- **A template whose tag ends in a comment, with more after it on the line, is not parsed.** Erubi
  comments out the rest of that line (`<%-# note %><%= x %>` never runs `x`), and rwr read it as
  live code. Such a template counts in `templates_skipped`. A `#` after code in a tag
  (`<% x # note %>`) is not yet caught.

## 0.7.0 — 2026-11-22

**Existing rules can match more, and keep more of the source -- re-run your rule fixtures.** Patterns
you already have change meaning in four ways:

- A hash or keyword-argument pattern matches its entries in any order (D127).
- A `def` pattern's keywords match in any order, and a `*$P` beside other parameters is a run of them,
  so `def put($A, *$P) = _` now matches `def put(a, *rest, b)`.
- An anonymous `*`, `**` or `&` parameter in a pattern is a wildcard, not that literal parameter (D129).
- A rewrite keeps the source's spelling of every entry it keeps: `:body => b` stays `:body => b`
  rather than becoming `body: b`. Update any `output:` that expected the old re-render.

**`where:` takes `value:`, a list of literals a capture may be.** `$V: { value: [200, '"200"'] }`
lets one rule cover `status: 200` and `status: "200"`. Each entry is written as Ruby and compares as
it would in `match:`. YAML strips its own quotes, so the Ruby string `"200"` is written `'"200"'`
(D131).

**A bare `*`, `**` or `&` is a wildcard a template can forward.** `match: '$S.to_return(status: 200, **)'`
with `rewrite: '$S.to_return(**)'` drops `status: 200` and keeps every other entry where it was --
Ruby's own anonymous forwarding, with no name to invent. In a parameter list `*` and `**` are runs of
positional and keyword parameters and `&` the block parameter, so `def fetch(*, legacy:, **) = _` ->
`def fetch(*, **) = _` removes one parameter and leaves the rest and the body alone. A pattern holds
one of each; a second, or one in `rewrite:` that `match:` lacks, is an error. A pattern that already
spelled an anonymous `*`, `**` or `&` parameter now reads it as a wildcard (D129). Positional
parameters match as exactly as keywords: `$A` only a required one, `$A = _` only an optional one, so
`def fetch($A, $B = _, *) = _` -> `def fetch($A, *) = _` drops the optional parameter in place.

**A `def` pattern with no body says so.** `def fetch($A)` was reported as "formal argument cannot be a
constant", an artefact of rwr's own placeholder repair; it now reports Ruby's error for the pattern as
written and suggests adding `= _`.

**Hash entries and keyword arguments match in any order.** `to_return(status: 200, **$REST)` now
finds `to_return(body: b, status: 200)` too, and `**$REST` takes every entry the pattern did not name.
A rule that flanked a key with two rests to reach it anywhere can drop to one. Positional arguments
and arrays still match in order, and so does a hash pattern with two rests. A source hash holding
`**opts`, a repeated key, or a key known only at runtime (`k => 404`, `CONST => x`) is matched only by
a pattern that positions its entries, since a later key overrides an earlier one. A rewrite never moves an entry: on a site whose order differs from the
pattern's, kept entries are edited where they stand and dropped ones deleted, and a template that adds
or reorders entries there is refused (D127).

**Dropping a hash entry keeps the lines around it.** `foo(**$A, status: 200, **$B)` -> `foo(**$A, **$B)`
on a multi-line call deleted `status: 200` and pulled the remaining entries onto one line; now only the
entry and its separator go, and a comment beside it refuses rather than moving onto the line above.

**Dropping arguments takes their comma and keeps their comments.** Emptying a keyword hash through
`**$R` could strand its comma -- on a call without parentheses, `foo 1, status: 200` became `foo 1,` and
the next line its argument -- or write `x.to_return(,)` and refuse the whole file. The separator now goes
with the arguments (`x.to_return(status: 200,)` -> `x.to_return`, `foo(a: 1, &b)` -> `foo(&b)`), and a
rewrite that would delete or strand a comment refuses, naming the comment's line.

**An edit tidies the whitespace at its own seam.** Removing or inserting text no longer leaves a space
before a closer (`body: "abc" )`), a line of only spaces, an emptied `(\n  \n)`, trailing whitespace or a
doubled space. Only whitespace touching the edit moves; the rest of the file keeps its bytes (D128).

**Emptying a call's arguments drops its parentheses after `.` or `&.`.** `x.to_return(status: 200)`
becomes `x.to_return`, not `x.to_return()` — unless what follows would then read as an argument
(`x.foo() -1`). A receiverless call keeps `()`, since a bare `foo` may be a local variable, and so does
one after `::` (`X::Foo()`), since `X::Foo` is a constant.

**A `def` rewrite that keeps the method's name is not a rename.** A refused file is reported with its
own reason and refused alone, rather than refusing the whole run as a half-applied rename, and the
rewritten `def` is no longer listed among the occurrences the rule could not account for.

**`foo(*$A, **$B)` matches each call once.** The run could also take the keyword arguments, so `find`
reported every call with keywords twice and `rewrite` exited 4 asking for a rerun that changed nothing.
Keywords now go to the `**` slot, as in Ruby.

**`rwr test` names the rule that rewrote a fixture.** A case runs every rule in its file, so a wider
rule earlier in the file can rewrite a later rule's fixture; that failure now says
``rewritten by shadow rule 1 (`$S.to_return(status: 200, **)`)``, and `--json` lists it under
`rewritten_by`. Each failure is labelled with the rule declaring the case and the case's number within
that rule's `tests:`; rules in a list file, which share the file's id, read as `<id> rule N` (D130).

## 0.6.10 — 2026-09-25

**A rename now moves a definition a concern contributes.** A method defined in a module the class
includes is the class's method, so renaming `Account#suspended?` moves the `def` in the concern along
with the call sites. Previously the call sites moved, the definition did not, and the run reported that
same definition while exiting 1 — a half-applied rename on any Rails app, since 85 files in mastodon
and 208 in rails define an `ActiveSupport::Concern` (D123, D124).

**Unless another class includes the same module**, in which case the definition is left alone and
reported. Moving it would rename a method you did not ask about while that class's own call sites
stayed behind, so rwr declines and exits 1. Roughly half of concern modules have a single includer and
are reached; a third to a half are shared and are declined. `extend` is never reached by an instance
rename — it puts the module's methods on the singleton table.

**An `attr_accessor` rename now carries the writer call sites.** One macro defines `label` and
`label=`, so renaming the symbol renames both, and `w.label = 1` moves with it — it used to be left
behind, raising `undefined method 'label='` at exit 1. A hand-written `def label=` is a separate method
and neither it nor its callers move. `w.label += 1` and the other operator-assignment forms are still
not reached (D125).

**An `attr_accessor` rename no longer warns that it half applied.** The "moved call site(s) but no
definition" check was keyed on the literal macro name and never recognised the macro rules a designator
expands to, so a complete rename exited 1 with the wrong reason. It still fires where the macro
genuinely sits outside the path you gave it (D126).

**A rename no longer half applies itself, by three separate roads.** A rename is one edit across a
definition and every call site; moving one end without the other raises `NoMethodError`.

- A file rwr cannot rename — because the new name is already a local variable there — no longer lets
  every *other* file be written. The run refuses whole and writes nothing, as it already did for an
  `rwr:ignore` directive that accepted half a rename (D110). A rule that moves no definition has
  independent sites and still declines just the one file.
- **A method whose body is empty is now renamed.** `def label; end` was matched by nothing, so its
  call sites moved and the definition did not — at exit 0. The parameter list never mattered; the
  empty body was the whole trigger. This reaches 403 more definitions on rails and 57 on mastodon,
  and loses none. It also lets the shipped rules see an empty *block*, so `select { |x| }.first`,
  `map { |x| }.compact`, `select { |x| }.size` and `!any? { |x| }` now rewrite.
- **`rwr rewrite` exits 1 when it moved call sites but no definition.** The edit it made is real and
  stays written, but the rename is not finished, so a script no longer reads success. This is the only
  case where `rewrite` returns 1, and `docs/internal/cli-conventions.md` said it never did — that was
  wrong. It fires where the definition sits outside the path you gave it (previously silent), where
  the definition sits outside the path you gave it (previously silent).

## 0.6.9 — 2026-09-24

The shell examples in `README.md`, `docs/` and the Claude skill are now run by the test suite against
a fixture repo, and must produce the effect their verb promises rather than merely exit 0. Two had
shipped broken: a `-d` deletion that deleted nothing, and a residue illustration the engine could not
produce. An example that is illustrative rather than runnable marks its fence ```sh ignore.

**A receiver written without its namespace now means what Ruby means by it.**
`Account.new.display_name` inside `module Billing` is a call on `Billing::Account`: a rename of the
top-level `Account` no longer rewrites it — it is reported instead — and a rename of
`Billing::Account` now does. The same applies to a receiver inferred from an assignment,
`a = Account.new`. A `type:` constraint in a hand-written rule narrows the same way.

**A concern mixed in by a relative constant path is part of the blind-spot report again.**
`include Helpers::Numeric` inside `module App` had its `def` and the implicit-self calls in its body
dropped with nothing said; only the fully-qualified spelling was reported. On rails that was
`ActiveModel::Type::Helpers::Numeric#cast`, an override on three numeric types, missing from every
report.

**Template residue is no longer multiplied by the number of sub-rules.** A name occurring twice on
one template line was reported up to nine times per site — 457 entries for 115 distinct sites on a
real repository. The template account is the weakest evidence rwr produces and the most likely to be
skimmed; inflating it was the wrong direction.

**A truncated residue report now names a definition it could not move.** The triage footer counted
only calls and symbols, so it pointed you at symbols while a `definition` — the one context that
means the rewrite you just applied does not hold together — went unnamed and could fall inside the
"and N more".

**Every redundant pair of a hash now converts in a single pass.** `{ name: name, value: value }`
converted `name`, reported `rewrote 1 site(s)` and exited 0 — a run that had done half the job looked
finished, and nothing asked for the rerun that would finish it. One `style/hash-shorthand` pass now
converts 196 sites on rails and 146 on mastodon where it converted 130 and 106, and leaves nothing
behind: the same result the previous release reached only after five passes. More generally, wherever
a pattern's `*$REST` or `**$REST` can sit in more than one place, each placement is its own match, so
`find` reports one per placement rather than one per node (D118).

**A review suggestion now covers the line rather than the site.** Where two changes land on one line,
each suggestion was rendered against an otherwise untouched line, so applying one reverted the other.
`at` in `-j` carries one entry per run of changed lines; `at.len()` may now be smaller than the site
count.

**A pattern whose call carries a trailing argument no longer refuses, and no longer rewrites
wrongly.** `$R.select { |$P| $B }.first($A)` refused with a parse error about a hash literal, on
source containing no hash — a call's absent slots are not counted, so the pattern's argument list and
the template's block both looked like the second child and were paired. The same mispairing the other
way was silent: `$R.map { |$P| $P.$M }` → `$R.pluck($M)` wrote `xs.pluck name` at exit 0, which is not
the parenthesized call the template asks for. Both are correct now (D119).

**`performance/pluck` reports instead of rewriting.** Nothing can tell rwr whether a symbol names a
column, and measured on two corpora about a third of matched symbols plainly do not — 211 of 656 on
rails, 88 of 278 on mastodon. `map(&:save!)` became `pluck(:save!)`, which saves nothing, and a model
that overrides an attribute reader returned different values. Its caveat was also wrong about
ActiveSupport: `Enumerable#pluck` is `map { |e| e[key] }`, a subscript, so it fits an array of Hashes
and raises on `Array(params[:id]).map(&:to_i)`. It now names four conditions checkable at the site.

**`performance/relation-count` is gone.** `Model.group(:kind).to_a.size` is an Integer and `.count` is
a Hash, silently, and the rule language cannot exclude a chained `group`. It had nothing to weigh
against that: 0 sites on mastodon, and all 76 on rails are in ActiveRecord's own tests asserting on an
array they meant to materialise (D117).

**`performance/sum` names every way it changes the answer**, and `performance/relation-size` sees a
string condition. **`performance/possible-n-plus-one` covers more iterators** — `detect`, `group_by`,
`partition`, `sort_by`, `min_by`, `max_by`, and `each_with_index`, which needed a rule of its own
because a block's arity is part of its shape. `find_each` is deliberately excluded: it took a real app
from 91 findings to 133, and 35 of the 42 new ones were visibly eager-loaded already.

**A finding that spans lines is reported whole.** A leading-dot chain came back as its first line — the
bare receiver — for a site reaching through three calls. The offsets in `-j` were right all along.

**A rule with no `rewrite:` no longer warns that it rewrote**, and `check` says "would rewrite".

**`same_name_as` no longer reads `a()` as a read of `a`**, so `style/hash-shorthand` leaves
`{ a: a() }` alone. With a method and a local of the same name in scope, the shorthand prefers the
local, so the rewrite changed which one the program reached (D116).

**A pattern's `.` no longer matches `&.` below the pattern root.** `style/inverse-any` was rewriting
`!xs&.any? { … }` to `xs&.none? { … }`, which flips the guard on a nil receiver, and the same
mechanism turned `x = x&.+(1)` into `x += 1`. A rename still reaches safe-navigated call sites and
still preserves `&.`; a rule that wants `&.` in a nested position writes it in the pattern (D115).

**Fixed: rewriting an expression containing a heredoc ate the newline after its terminator.**
Deleting or replacing a heredoc argument fused the following statement onto the replacement —
`foo(<<~EOS) … EOS` then `baz` rewrote to `barbaz`, with `baz` becoming an argument. The result
parsed, so nothing reported it. Prism's `closing_loc` slice is literally `EOS\n`, and
`effective_range` unioned the line break that belongs to the statement list rather than the node.

**Fixed: a rule whose `match:` continues past the block left the trailing element behind when the
expression contained a heredoc.** `<<~TXT.lines.select { … }.size` rewrote to `…count { … }.size`,
applying `.size` to an Integer and silently changing the value. Both symptoms are one cause — the
range used for the splice was not the range the match covers — and the heredoc guard that already
existed simply never reached these rules. Affected `performance/count`, `detect`, `exists`,
`filter-map` and `find-by`; no rule needed changing (D111).

**`performance/reverse-each` now reports instead of rewriting.** `each` returns its receiver, so
`reverse.each` and `reverse_each` evaluate to different things wherever the value is not discarded,
and a rule cannot tell which. It still finds every site; applying one is now your call. **If you ran
this rule, the sites it rewrote are worth a look** — any where the value was assigned, chained,
returned or passed as an argument changed meaning (D112).

**`rspec/redundant-stub-return` now matches only `receive(:m).and_return(nil)` and
`receive(:m).with(…).and_return(nil)`.** It previously removed the clause from chains that had
already set an implementation — after `and_yield`, after an earlier `and_return`, after `and_raise`
(where `and_return(nil)` was *suppressing* the raise), and from a `do`/`end` block implementation.
**If you ran this rule, check any stub whose chain had more than `with` in it** (D113).

**`performance/string-replacement`'s unsafe note was wrong.** It warned about `tr`'s `^` negation and
trailing backslash, both of which are literals at single-character length; it now names the receiver
instead. No change to what the rule matches.

**A `# rwr:ignore` directive can no longer accept half a rename.** A rename is one edit across a
definition and every call site, so a directive on either end left the other calling a method that no
longer exists — and `rewrite` exited 0 having written it, while `check` on the same tree exited 1.
Both verbs now refuse the whole run at exit 5, write nothing, and name the directive. Delete it to
rename every site, or, if that site means a different method of the same name, name the class it
belongs to. Rules that move no definition, and `find`, are unaffected (D110).

**Directives written in templates are reported instead of silently doing nothing.** A `rwr:ignore`
in an `.erb`, `.haml` or `.slim` file never suppressed and was never mentioned, while `rewrite`
edited the site anyway. rwr cannot honour one — ERB is read by stitching its tag bodies into a single
program, which discards the markup a directive's scope depends on — so it now says so, under the new
`template_directives` field and a line of stderr. Put the exception on the Ruby the template calls.

**Where two directives cover the same finding, the narrower one accepts it.** Document order decided
before, so a directive above a `class` absorbed the finding and the specific one at the site was
reported stale — the comment documenting the actual exception was the one you were told to delete.

**A directive comment is no longer counted as residue.** Because a directive names the id it
suppresses, it reported itself as a blind spot a human should review, raising the headline number by
one with no way to drain it short of deleting the suppression.

**A scope now bounds the suppression audit.** Under `--diff`, `--since` or a `file:line` range, a
directive outside the scope is neither counted as accepted nor reported stale, so the acceptance
count a reviewer acts on is the change's rather than the whole file's (D108).

**Overlapping path arguments are walked once.** `rwr rewrite all w.rb w.rb`, `rwr check all z.rb .`
and `rwr check all app/ app/models/` counted every shared file twice, including in the suppression
audit (D109).

**`--sarif` and the SARIF 2.1.0 output are removed.** Nothing was consuming them, and a second
structured format had to be kept in step with `-j` by hand — which is how `rwr find '<pattern>'
--sarif` came to write zero bytes at exit 0. `rwr check -j` carries the same data, and
`script/pr-suggest.sh` builds the pull-request comments and suggestions from it. The shipped
workflow's `annotate` mode goes with it (D107).

**A Sorbet signature now names the class it actually says.** `sig { returns(Helpers::Thing) }` means
`Helpers::Thing`, not the top-level `Thing`, and a bare `returns(Thing)` inside `module App` means
`App::Thing` when there is one — the lexical rule every other constant already followed. Before, a
rename of the namesake rewrote the call and left the definition alone, for a `NoMethodError` at exit
0 with nothing in either report. The same reading reached `T::Struct` fields, `params(...)`,
`T.class_of(...)` and `type:` in a hand-written rule, so a `check` in CI carried it. `T::Array[X]`
still resolves to `Array`.

**Two classes sharing a short name no longer share a signature.** The index was keyed on the bare
last segment, so `Alpha::Parser` and `Beta::Parser` overwrote each other and a call's answer depended
on which *unrelated* files were in the run's path set — a `spec/` double sharing a class name with
app code was enough.

**A block parameter now shadows the name it reuses.** `[Gadget.new].each { |t| … }` inside a method
whose `t` is a Widget read the block's `t` as a Widget, and a rename moved a call on an object that
never had the method. The site is reported rather than rewritten now, for a signature-typed parameter
and an assigned local alike.

**`self` inside `class << self` resolves.** It was read as the `class << self` marker rather than a
class name, so `self.display_name` there was reported as unaccounted-for while the identical call
written without `self.` was rewritten.

**A match that rests on a Sorbet signature now says so** — a paragraph on stderr naming the sites,
and `via: "signature"` per match in `-j`. rwr believes a `sig` over what the code plainly does, which
is the right call and `srb tc` owns the disagreement; the point is that you can now see which line to
check. Absent when no signature contributed, so an untyped repo's document is unchanged.

**Columns are counted in characters, not bytes.** On a line carrying a non-ASCII character before
the match — an accented name, an i18n string, a curly quote pasted from a word processor — every
column was reported past where it is, in the text report and in `-j` alike. Anything storing rwr
columns will disagree with the new ones on those lines.

**`# rwr:ignore` is read only when the marker opens the comment.** A comment *about* the convention,
or a `# TODO: add rwr:ignore style/x here`, used to silence the site it described and report its
remaining words as rule ids nothing has. `#rwr:ignore` with no space still works; a directive
written inside an `=begin`/`=end` block is no longer read as one. Measured across rails, discourse
and mastodon: all 233 real `rubocop:` directives open their comment, none sits mid-comment.

**A rule id written twice on one directive is counted once**, instead of printing that comment's
`file:line` twice in the stale report. The stale and unknown lists also name their remainder when
truncated, as every other capped list already did, and count rule ids rather than directives — a
directive naming three dead ids is three rows, and now says so.

**Fixed: a scoped run decided what was in scope by the span it matched, not the bytes it writes.**
A rename matches a whole `def … end`, so an edit anywhere in a method body pulled the signature into
scope and rewrote a line the scope never named — defeating the documented CI gate, where a rule with
two thousand pre-existing sites is not supposed to fail a pull request that added three. Scope is now
the union of the edit ranges (D105, following D15's conflict unit). **If you relied on a scoped run
reaching a definition from a change inside its body, name the definition's line instead.**

**A scoped run that rewrites a site spanning lines the scope did not name now says so** — on stderr,
and as `wrote_beyond_scope` in `-j`. A site is rewritten whole or not at all. The field is absent
when nothing widened, so an unscoped document is unchanged.

**`--diff` and friends scope the sites, not the residue.** The account of what rwr could not reach is
computed over each whole file it read, and never moves the exit code (D106).

**`PATH:N` past the end of a file is an error (exit 2)** rather than a silent clean no-match.

**Fixed: a qualified designator answered about a class in a different namespace.**
`rwr check 'Sales::Account#display_name' -r full_name app/billing` reported a rewrite in
`Billing::Account` — the class the path scope had explicitly excluded. Widening a short name to the
single class whose qualified name ends with it is the rule for an *unqualified* name only, and it was
being applied to any name whose last segment had one candidate. So any run that could not see the
class you named — a path-scoped run, or one whose file failed to parse — quietly answered about its
namesake, at exit 0. A written namespace is now taken at its word. **Rerun any rename you ran with a
qualified designator over a subset of the tree.**

**Fixed: a rename rewrote the call sites of every class sharing its class's last segment.** With a
top-level `Account` and a `Billing::Account`, `rwr rewrite 'Account#display_name' -r full_name`
rewrote both classes' calls and only one class's definition — a `NoMethodError` at exit 0 with an
empty residue list. Where several namespaced classes share a name and none is top-level, it rewrote
the call sites of all of them and the definitions of none. A receiver is now spelled
`Billing::Account`, as the definition side has spelled it since the last release. Classes living
under a shared last segment are 23% of rails, 10% of discourse and 24% of mastodon. **For
hand-written rules, `type: Account` no longer matches a receiver written `Billing::Account` —
qualify the constraint, or add `subclasses: true` so the hierarchy is built. Rerun any rename of a
method on a class whose name is not unique.**

**Fixed: a rename missed every call that passed an argument.** `Widget#label` reached `w.label` and
not `w.label("y")`, reporting the latter as residue — so for a method with a required argument the
definition moved and every call site was handed back to you. Roughly a quarter of explicit-receiver
calls in rails, discourse and mastodon carry an argument list; on discourse, `Guardian#can_see?` went
from 1 site and 226 residue entries to 101 sites across 25 files. Explicit-receiver, `send`/
`public_send` and implicit-self calls all take an argument list now, at no measurable cost — the file
prefilter admits exactly the same files. **Rerun any rename of a method that takes arguments; its
report was not complete.** Calls carrying a *block*, a block argument, or a receiverless `send` are
still reported rather than rewritten.

**Fixed: `style/hash-shorthand` turned a symbol into a method call.** `{ a: :a }` was rewritten to
`{ a: }`, which calls a method `a` instead of holding the symbol — a different program, and one that
still parses, so nothing downstream caught it. It shipped in `rwr rewrite all`, with no flags.
`same_name_as:` now requires one side to be an expression that *reads* the identifier, which is the
correspondence it was written for. Across rails, discourse and mastodon this removes 28 wrong
rewrites. **If you ran `rwr rewrite all` or this rule, check your diff for `{ key: }` where the value
used to be `:key`.**

**Fixed: a namespaced class-method designator refused to run.** `rwr find 'Foo::Bar.connection'`
exited 3 with "pattern is not valid Ruby" in all three verbs, after correctly announcing what it had
read — because `def Foo::Bar.connection` is a Ruby syntax error and rwr built that pattern
internally. The receiver is parenthesised now. `Foo::Bar#connection` was unaffected; only the
class-method form was broken, which is the form the previous release's advice to "qualify an
ambiguous name" pushed you toward.

**Fixed: renaming an instance method rewrote the class method's macros.**
`attr_accessor`, `define_method`, `alias_method` and the visibility macros inside
`class << self` configure the *class* method of that name, so an instance rename
that rewrote them broke every class-method caller — and reported `residue: []`
while doing it. The enclosing body now settles which method table a macro lands
on, so a class rename reaches them, which it previously could not. **Rerun any
rename of a method whose class also defines one of the same name in
`class << self`.**

**A class designator resolves against the classes the run can see.** An
unqualified name means the class of exactly that name if the run can see one, and
otherwise the single class whose qualified name ends with it: `Account#display_name`
finds `Billing::Account` where that is the only Account, and means only the
top-level one where both exist. Previously a namespaced class was unreachable by
its short name, `subclasses: true` was inert for one, and a top-level rename
reached subclasses of its namespaced namesake — on rails, 84% of classes are
namespaced. Where several classes share a last segment and none is top-level, the
short name now matches none of them rather than choosing between them. **If you
relied on a short designator reaching a namespaced class that shares its name
with a top-level one, qualify it.**

**A designator naming an operator or writer method is refused.** `Account#==` and
`User#name=` used to fall through to the pattern path, where `#` opens a Ruby
comment and the argument silently became the bare constant `Account` — a
different question, answered at exit 0. All three verbs now refuse at exit 5 with
the same message. Renaming operators and writers is not yet supported; the
refusal says so instead of answering something else.

**Fixed: a dynamic reach in a file of its own was never reported.**
`public_send("display_#{attr}")` contains no part of `display_name`, so a file
holding only a computed reach was dropped before it was ever parsed — and its
blind spot with it. The same code written beside the definition was reported all
along, and splitting a dispatcher from the definition it reaches — a decorator, a
serializer, a form object — is ordinary app structure: 50 files in rails and 55
in discourse hold such a reach. **Rerun any rename whose report you trusted as
complete.**

The prefilter now searches for the dispatchers as well as the name, which makes a
rename slower on a large repository: `check` over discourse costs roughly half a
second more for an uncommon name. The account of what a run could not see is
worth that.

**Fixed: a rename written as `attr_reader`, `define_method` or `alias_method`
reported an empty residue list.** 0.6.8 fixed this for a bare `def` pattern (D97)
and left the four macro spellings behind: the rule claimed to account for the
rename, had no name to search for, and printed `residue: []` — which reads as
"nothing left over" and meant "nothing was looked for", with every caller broken
and unmentioned. The identical rename spelled as `def` reported all of them.
**Rerun any rename written as a macro pattern.**

**A regexp naming the moved method is now reported as prose.** `/display_name/`
is not a string, so nothing scanned it and a rename left every pattern written
against the old name behind without a word. A regexp whose anchor abuts the name
(`/\Adisplay_name\z/`) is still missed — the `\A` reads as part of the word.

**`find` now reports what it could not see, the way `check` already did:** files
that did not parse (`unparsed`), template occurrences found by text search
(`template_residue`, `templates_skipped`), and the suppression audit. Previously a
Ruby file with a syntax error was dropped from a `find` run with no signal on any
stream, and the template hit `find` printed in text mode was absent from `-j`.

**New `unreadable` field on every report:** a file rwr could not open. It used to
answer byte-for-byte as an empty file does, under every verb.

**New `unknown_suppressions` field:** a `# rwr:ignore` naming a rule the run does
not have. It silenced nothing and said nothing; it now says so, and names the rule
you probably meant when the id differs only by namespace, case or separator. This
is kept separate from `stale_suppressions` on purpose — stale means rwr ran that
rule and it fired nowhere, so delete the comment; unknown means rwr never ran it,
so the finding it meant to accept may still be live.

**`-J`/`--ndjson` is now the same document as `-j` on one line, for every verb.**
`find -J` used to emit one bare row per match, which dropped residue and the
unread files entirely. If you parse `find -J` line by line, read one object
instead.

`--profile`'s `parsed` count no longer counts files that failed to parse, and
names the `unparsed` and `unreadable` buckets.

Report schema 5 → 6.

Docs, from the same round of testing: the worked example for `prose` residue in
`docs/getting-started.md` was a spec description, which the class-scoped form it
demonstrated can never report — what scopes residue to a class, and that the
classless `#display_name` is the wide net, is now written down. The residue report
goes to **stderr**, which nothing said; the `-d` examples used a parameter list
that matches only one arity; and `docs/internal/cli-conventions.md` described an
NDJSON event stream with a `finished` terminator that has never existed, along
with two flags that were never built.

## 0.6.8 — 2026-09-07

**A rename now reports the name left behind in strings.** A method's doc comment was already
accounted for; the error message it raises was not. `raise ArgumentError, "display_name needs a
Router"` names a method a rename has moved, and it is the text a developer sees when they get the
call wrong — so it is now reported as `Prose`, alongside the comments. Reported, never rewritten:
prose containing an identifier may be naming it or using an ordinary word, and rwr cannot tell (D96).

`Prose` is deliberately not `String`. A string that *is* the name may be a live dispatch and will
break; a name mentioned inside one is documentation and will go stale. Only standalone mentions
count — `t("accounts.display_name")` is an i18n key, not prose about a method.

Prose is scoped to the class like a comment, so a rename of a common name does not report every
string containing that word. For the wide net, use the classless form: `rwr find '#display_name'`
has no class to scope by and reports mentions everywhere.

**Fixed: a `def` rename reported an empty residue list instead of what it missed.** A pattern whose
root is a `def` produced no search anchors, while still claiming to account for the rename — so it
printed `residue: []`, which reads as "nothing left over" and meant "nothing was looked for". Rerun
any rename written as a bare `def …` pattern; the designator and `method:`/`rename:` forms were not
affected (D97).

**A `$$$A` pattern now names the rwr spelling.** Prism reports "unexpected constant", which describes
the symptom; the error now adds that a run of nodes is `*$NAME` — `foo(*$A)` matches any argument
list.

## 0.6.7 — 2026-09-04

**Fixed: a malformed `rename:` silently did nothing.** A rename target that is not a Ruby method
name — a typo, an empty string, `Account.other` — built templates like `def (*$P); $B; end`, which
match nothing. The run then reported every site as residue and exited 0, so the mistake read as
"clean, nothing to do". It is now refused at exit 3, naming the bad value. A rule file could hit
this long before the CLI took a method name, so re-run any rename that has only ever reported
residue.

`-d` on a method refuses (exit 5) rather than renaming it to the empty string. Deleting a method is
not a rename: the definition and the call sites go separately, and removing one without the other
leaves a `NoMethodError` — so rwr will not guess which was meant.

`--help` now documents both kinds of argument. `find` describes the full placeholder set
(`$NAME`, `*$NAME`, `**$NAME`, `_`, `*_`) alongside the method notation and the `#`-is-a-comment
hazard; `check` and `rewrite` say that `RULE` takes a method too, and that `-r` is then the new
name rather than a replacement template.

## 0.6.6 — 2026-09-04

**Ruby's method notation now works wherever a rule is named.** `rwr check 'Account#display_name'`
reports every site of that method — the definition in all three spellings, explicit-receiver calls
narrowed by class and kind, `send`/`try` with a literal name, the `attr_*` and visibility macros,
`define_method`/`alias_method`, and implicit-self calls inside the class — and proposes no edit.
`Account.display_name` is the class method, `#display_name` is the method on any class. This
previously answered "no such file, directory, or built-in rule" (D94).

`rwr rewrite 'Account#display_name' -r full_name` does the whole rename with no YAML file. Naming a
method with no new name for it now refuses (exit 5), rather than reporting its sites and exiting 0
having written nothing.

A rule that reports rather than rewrites no longer has its own findings listed back as residue.
Residue means "neither rewritten nor shown to you", and a finding rule rewrites nothing, so every
site it reported used to come back twice.

**`rwr find 'Account#display_name'` now finds the method.** It used to read `#` as a Ruby comment,
parse the argument as the bare constant `Account`, and report every mention of it at exit 0 — a
confidently wrong answer. Going the other way, write `Account.display_name()` for the literal call
shape (D95).

find, check and rewrite now run one pipeline, so a method names the same sites under all three — a
preview can no longer cover less than the apply. find keeps observation polarity: exit 0 when there
are sites, 1 when there are none. The reading rwr took is printed to stderr and carried as
`interpreted` in `-j`.

`find -j` now carries `residue` and `suppressed`. It used to collect residue, print it, and drop it
from the document, so an agent got matches with no account of what the search could not see.

**Fixed: whether a literal receiver matched used to depend on how it was declared.**
`rwr find 'widget.status'` matched `widget.status` when `widget` was an inherited reader and missed
the identical line when `widget` was a method parameter or a block variable — Prism gives a bare name
a different node kind depending on the scope around it, and a pattern is parsed with no scope. The
miss was silent: zero results and exit 1, the same answer as "no such code exists". A repo-wide
rename therefore rewrote some sites, skipped others, and reported success. Both spellings now
correspond wherever the identifier sits below the pattern root (D93).

A bare pattern still means the method call, so renaming `Account#display_name` does not touch a local
variable that shadows it.

**The `rwr-phase0` binary is gone.** It existed to collect the Phase 0 measurements, which are
done and recorded in `docs/internal/phase0-results.md`. `cargo install rwr` now installs only
`rwr`; delete any stray `~/.cargo/bin/rwr-phase0` by hand.

**The hierarchy's structural pre-filter is gone**, and with it the whole class of bug it kept
producing. A file used to be worth parsing only if it held `class` and `<`, or a mixin keyword —
a rule restating what the collector looks for, which drifted from it every time the collector grew.
It cost two silent under-reports (`module_function`, then constant aliases): the collector was
correct both times and never got to run, and a dropped file is indistinguishable from a file with
nothing in it.

Measured rather than argued, and the measurement went against the plan — which was to *derive* the
filter from the collector rather than delete it:

| | files parsed | hierarchy phase |
|---|---|---|
| with the filter | 60 of 3,321 | 56.5ms |
| without it | 60 of 3,321 | 41.8ms |

It saved no parses, because the per-round search already requires a file to name a class known to be
in the tree — and running it over every file cost more than the scans it saved.

It was also hiding a third gap. A file is a candidate only once, so an alias to a class discovered in
a *later* round — `Widget = Premium`, where `Premium` arrives in round two — was filtered out before
its round came. Every file being a candidate closes that by construction.

**A rename follows constant aliases.** `Alias = Account` is a second name for one class, so
`Alias.new.display_name` is `Account#display_name` — and a rename that stopped at the spelling left
a `NoMethodError` behind. Chains resolve (`A = B; B = C`) and a cycle stops rather than spinning.
Only a bare constant counts: `LIMIT = 5` names no class and `Klass = Class.new` names one rwr
cannot follow, so both are left alone.

The file holding an alias needed the hierarchy's attention and had no way to ask for it — no
`class`, no `<`, no mixin keyword. A file naming one of the classes the rules are about is now a
candidate whatever its shape. That stays selective because the roots are specific class names:
measured on rails, it takes the hierarchy from 58 files parsed to 60, out of 3,321.

**A rename rewrites the symbols that name its method, instead of reporting them.** `attr_accessor
:display_name`, `private :display_name`, `alias_method :old, :display_name`, `define_method(:display_name)`
— the family a rename most often left broken. The argument is D85's argument for `send`, already
accepted there: the name is a literal in the source, and the only open question is which class
receives it, answered here by lexical scope rather than receiver narrowing.

An allowlist is what makes it safe, at the bar `DEFINERS` already sets — every symbol the macro
takes must land on the enclosing class. `delegate :display_name, to: :account` forwards to *another*
class and stays residue; so do `validates` and the callbacks. Multi-symbol macros keep their
siblings and layout: `attr_accessor :a, :display_name, :b` becomes `attr_accessor :a, :full_name, :b`.

**The property tests could not see a refusal, which is how a false refusal shipped.** Every one of
them asserted the run had not *errored* (exit 2); a refusal is exit 5, discards the whole
transformation, and leaves the files byte-identical — so an assertion that they match the original
passed with flying colours. The suite could not tell "did nothing because there was nothing to do"
from "did nothing because it gave up".

They now assert on refusal, and on the per-file message too, because a run over many files can
refuse some and finish with a different code — which is exactly what the round-trip test read
straight through.

A new property runs *changing* rewrites over real code, since an identity rewrite emits zero edits
and never reaches the result checks at all. Measured before being written: with the nested-capture
guard removed it refuses on `$R.freeze` over rails, at a real `Date.today.freeze.freeze`. It is the
test that would have caught it.

## 0.6.5 — 2026-08-24

**If a rewrite that used to work now refuses**, that is these two new checks, and it is worth
reporting rather than working around — they are built to skip whatever they cannot judge, so a
refusal means one of them is wrong. Both name what they saw and what they expected, so the message
is the bug report. There is no flag to disable them: a check you can turn off stops being a
guarantee, and the honest fix for a false refusal is to narrow the check.

**Bindings are verified too, not just shape.** A splice can produce the right shape around the
wrong code — `foo($A, $B)` emitted with its arguments swapped matches its own template perfectly —
and shape-checking alone cannot see it. A capture is spliced verbatim, so a metavariable the
template carries over from the pattern must hold byte-identical text afterwards. It doesn't, the
run refuses:

```
rwr: refused app.rb: the rewrite moved $A: it captured `a` before and `b` after,
so the result has the right shape around the wrong code
```

Same conservatism as the shape check: a capture the template drops, or one that cannot be rendered
contiguously (a heredoc), is not compared rather than compared wrongly.

And a capture another site rewrote is not compared either, because that rule is working rather than
failing. `$R.freeze` over `x.freeze.freeze` matches twice — the outer match captures `x.freeze` and
the inner one rewrites exactly that — so the text legitimately differs afterwards. A nested site
inside the capture's span is what tells the two cases apart; a site's own edits never land inside
its own captures, since a capture is carried over verbatim, so a corrupted splice is still caught.

**A rewrite is checked against the template it came from, not just reparsed.** `verify` catches a
splice that produces invalid Ruby and cannot catch one that produces *valid* Ruby meaning something
else — its own comment said so, and `!$X.empty?` → `$X.any?` writing `any?xs` proved it. Every site
is now re-matched against its template after the edits are applied, and a mismatch refuses the
whole transformation:

```
rwr: refused app.rb: the rewrite produced `any?xs`, which is not what `$X.any?`
describes -- valid Ruby, and not the transformation the rule asked for
```

Conservative by construction: anything it cannot check it skips, and a skip is never a failure —
refusing a correct rewrite breaks a working run, where missing an incorrect one only leaves things
as they were. It declines to judge a deletion, a template carrying a sequence transform, one that
is not a single expression, and any site whose node it cannot locate again. Shape only, not
bindings.

Both checks run **in memory, before anything is written**, as they always have — there is no
partially-written file to undo.

**`$X.foo` no longer matches `foo(bar)`.** A call's optional children are dropped from the child
list when absent, so `receiver` and `arguments` both arrived as *the lone child* when the other was
missing — and the positional comparison lined them up. `$X.foo` matched a receiverless `foo(bar)`,
binding `$X` to the argument list: `CALL` with a receiver and `FCALL` with an argument reported as
the same site. The same collision let `$X.foo` match `foo { 1 }`.

Receiver presence is now compared before the children are. Only the receiver: a splat must still
absorb nothing, so `foo(*$REST)` matches `foo()`, and `foo` still equals `foo()`.

Renames were protected by accident — a `type:` constraint cannot resolve an argument list, so it
declined — which is why this survived. `rwr find` was not protected, and find is observation, where
over-reporting is as much a lie as a miss.

## 0.6.4 — 2026-08-23

**`extend self` and `module_function` no longer split a rename in half.** A module that extends
itself puts one method on both tables — `Util.foo` and `Util#foo` are the same method — and rwr
treated `kind:` as decisive, so a rename rewrote the definition and filed every call as residue, or
the reverse. The report looked complete either way, because the half it missed was reported rather
than dropped. `extend Other` is untouched: an ordinary mixin does not collapse the extending
module's own tables.

Underneath was a pre-filter bug that hid the feature working at all. The hierarchy reads a file
only if it contains `class` and `<`, or a mixin keyword — and a module using `module_function` has
none of those, so the file was dropped before parsing and the module never recorded. The collector
was correct and never ran. The pre-filter and the collector now read from one list. `extend self`
worked throughout because `extend` is itself a mixin keyword.

**`def Account.foo` is rewritten by a rename, not just reported.** It was never a matcher
limitation — the class-method expansion emitted `def self.foo` and a `def foo` inside
`class << self`, and simply not the third spelling. It needs no scope: the receiver written in the
source pins the class, which matters because such a definition usually sits inside a *different*
class, and that is exactly why it was missed.

**Bare `attr` counts as defining a method.** It was missing from the macros whose symbols name
methods on the enclosing class, so an unrelated class's own `attr :display_name` read as a reach
where the `attr_reader` beside it did not.

## 0.6.3 — 2026-08-23

**A definition's owner is its receiver, not its lexical nesting.** Ruby decides which class a
definition attaches to from the receiver; nesting only supplies a namespace. rwr read the owner off
the nesting, which was wrong three ways and silent every time:

| written | owner | rwr said |
|---|---|---|
| `class ::Bar` inside `module Foo` | `Bar` — `::` resets to top level | `Foo::Bar` |
| `class << Foo` inside `class Bar` | `Foo`'s singleton | `Bar` |
| `def Foo.bar` inside `class Bar` | `Foo`'s singleton | `Bar` |

The middle row was the worst: a rename of `Bar.bar` rewrote a method living on `Foo` at exit 0, and
a rename of `Foo.bar` reported **no residue** for the definition it had missed. An owner rwr cannot
name — `class << obj` — now gets a name no constant can spell, so a rule naming a real class matches
nothing inside rather than borrowing the enclosing class's. `class << self` is unchanged: `self` *is*
the enclosing class.

**Residue files a definition under its owner.** Every occurrence was recorded against the scope it
was written in — right for a reference, wrong for a definition. `def Foo.bar` was filed under the
class containing it, so the rename that cared could not see it.

`def Constant.name` is reported rather than rewritten: the definition pattern cannot match an
explicit constant receiver, and reporting what it cannot convert is the contract working.


## 0.6.2 — 2026-08-23

**A `type:` that cannot be a Ruby constant is refused at load.** `is:` has a closed set and rejects
an unknown value outright; `type:` takes a class name and would accept any string, so `type: string`
resolved to nothing and matched nothing without a word — silent, and in the direction that looks
like a clean run. A value not starting with a capital now refuses, and when the value is one of
`is:`'s own words it says so: *did you mean `is: constant`?* Every class in a `type_not:` list is
checked, not just the first.

The two predicates ask different questions and both are needed. `is:` is syntactic — which kind of
node this is. `type:` is semantic — which class the receiver resolves to. `type: constant` is
meaningless because a constant read is not a class.

**`style/sorted-constant-array` is no longer in the pack.** Sorting a constant whose order is
*meaning* — `PRIORITY_ORDER`, a migration sequence, anything positional — is a bug, and nothing in
the source tells the two apart. It bought tidiness and risked behaviour, which by the pack's own
standard belongs in your own rules directory rather than in a set run unattended. Nothing in the
shipped pack is held back as `unsafe:` for a style reason any more.

**Sequence transforms are documented for the first time.** `*$ITEMS` captures a run of elements and
a suffix reorders it — `.sort`, `.uniq`, `.reverse`, and the set is closed. The removed rule was
their only user in the pack, so the capability would otherwise have gone dark; it is now in
[rules/README.md](rules/README.md), in the skill, and pinned by end-to-end tests rather than unit
tests alone. An unrecognised suffix is still refused rather than written into your source.

**Refusals read as sentences.** They were printed with `{:?}`, so a typo'd transform arrived as
`UnknownTransform { name: "srot" }`. A refusal is the product of refusing rather than guessing, and
it costs the caller a round trip, so it now says what happened and what was expected — for every
refusal, not just that one.

**`cargo publish` no longer sweeps up files from outside the package.** `include` globs are
gitignore-style, so a bare `README.md` matches one at *any* depth — which pulled a gitignored
scratch file into the 0.6.1 tarball and blocked the publish. Anchored with a leading `/`.

## 0.6.1 — 2026-08-23

**`-e` now says when nothing could have resolved.** "Receiver did not resolve" meant two different
things — this receiver is hard, or there was nothing in scope to resolve it against — and they
have opposite fixes: write a signature, or stop editing the rule. The second now says so. The
check is whether the index read *anything*, not whether it read a return type; a repository whose
signatures are all `params(..).void` has no return types and is emphatically not empty.

**Computed dispatch that provably cannot reach the name is no longer reported.** `send("get_#{x}")`
produces names beginning `get_`, so no value of `x` yields `display_name` — that is a proof, and
the entry goes. The opposite inference, that `send("display_#{x}")` *does* reach it, stays a guess
and is never made: everything that cannot be disproved is kept, including a bare `send(x)` with no
static text at all. Only the outer literal run each side is used, since matching the middle is a
longer argument for a smaller gain.

**Sorbet signatures now yield parameter types, not just return types.** A return type answers
"what does this chain evaluate to"; a parameter type answers "what is this bare local", which is
what most code actually asks — `return if x.nil?` guards an argument far more often than a chain.
Reading them also meant not gating on the return: `sig { params(x: String).void }` states nothing
usable about the result and everything about the argument, and it is the commonest shape on a
command or a setter, so gating dropped every one. A type that names no single class is still
absent rather than guessed, so the local stays unresolved and a constraint declines.

**`type_not:` — exclude a receiver by class, safely.** Takes a list and means *resolves, and to
none of these*. Not the mirror of `name_not:`, deliberately: `name_not:` passes when there is no
identifier, but a type exclusion that passed on an unresolved receiver would turn a narrowing
predicate into a widening one, so an unresolved receiver **fails** it. Descent is always honoured
— "not an `ActiveRecord::Base`" means not an `Account` either — with no flag to set.

**`style/return-unless-nil` ships, narrowed by it.** `return if x.nil?` → `return unless x` is
wrong for a nilable boolean, and that is now expressible: `type_not: [TrueClass, FalseClass,
Boolean]`. `Boolean` is listed because `T::Boolean` is a constant path and resolves by its last
segment. The rule fires only where the type resolves, so a codebase with no signatures gets no
rewrites — pinned as a fixture, and `-e` says so per site rather than leaving you to wonder.

**A prefix operator is no longer treated as a method rename.** `!x` and `x.any?` both keep their
name in Prism's `message_loc`, and the structural diff took any two differing names for a rename —
so `!$X.empty?` → `$X.any?` wrote `any?` over the `!` and left the receiver's call standing:
`any?xs`. Ruby parses that as `any?(xs)`, so `verify` passed it. The same mismatch the other way
round (`$X.foo` → `foo($X)`) silently produced no edit at all while the run reported a rewritten
site. Names now correspond only slot for slot; anything else unwraps or re-renders the span.

**Four new rules, and a third family.** All four ship plain — none is held back, because a rule
that needs a flag before it is safe to run unattended is one the pack should not carry.

`style/inverse-any` — `!x.any? { }` → `x.none? { }`, and the `&:sym` block-pass spelling. A true
inverse: both ask about the predicate, so no element value splits them.

`rspec/redundant-stub-return` — drops `.and_return(nil)` from a stub, which returns nil already.
Matches through the chain, so `receive(:x).with(1).and_return(nil)` is covered; `and_return(nil, 1)`
is a different node and is not.

`rspec/be-empty` — `expect(x).to eq([])` / `eq({})` / `eq('')` → `be_empty`. What it drops is
assertion strength, not runtime behaviour: `eq([])` pins the type as well as the emptiness, so a
subject that regressed from `[]` to `{}` fails the original and passes the rewrite. That caveat
lives in each rule's `description:` — which reaches `-j`, SARIF and the pull-request comment —
rather than in `unsafe:`, which is reserved for rewrites that change what the program *does*.

`rspec` is the first family whose name is also a scope. A rule constrains the tree, never the
path — point it at the specs: `rwr check rspec spec/`.

**`rules/README.md` now states what the pack is designed to guarantee**: `rwr rewrite all app/`
is meant to be run unattended, on code you have not read. Safety comes from a rule not being in
the default set, never from a warning attached to one — a warning asks for vigilance, and
vigilance does not scale to ten thousand call sites. A rewrite that buys a measured win can carry
a caveat; a rewrite that buys only a reading preference cannot, because there is no amount of
tidier that pays for a `NoMethodError`.

**Inline review comments on a pull request, with an Apply button.**
`script/pr-suggest.sh` turns `rwr check -j` into review comments — an applicable ` ```suggestion `
block where a rule can fix what it found, a plain comment where it cannot (a finding, or an
occurrence a rename could not convert). Posted through the ordinary reviews API, so no Code
Scanning, no security alerts, and no `github-advanced-security` attribution, which is not
renameable and whose comments cannot be deleted.

Inline only and scoped to the diff: a review is about what *this* change introduced, and the full
account of a rename lives in the terminal and in `-j`. No summary comment — a preamble restating
what is visible inline is what makes a bot easy to mute.

The report carries what a suggestion needs: `end_line`, the rule's own `description`, and the
`replacement` text for the lines a site occupies.

**`script/pr-suggest.sh` runs against any pull request, from anywhere.** A URL or `owner/repo#N`
makes it fetch its own blobless clone, so the repo need not be checked out. It still needs the
source — rwr matches structurally, so it wants a parse tree and a diff hunk is not parseable
Ruby — but it no longer needs *your* checkout.

**`--sarif` is still there, for Code Scanning and other SARIF consumers**, but it is no longer the
recommended path for pull-request review. See [docs/github-actions.md](docs/github-actions.md)
for why.

**Findings are framed as simplifications, not violations.** A rewritable site now reads
"🎯 An explicit `return nil` says nothing `return` does not." rather than "a rule would rewrite
this". Nothing rwr flags here is broken, and calling it a violation earns a reviewer's scepticism
rather than their attention.

**`--sarif` emits SARIF 2.1.0, which is the whole GitHub integration.**
`github/codeql-action/upload-sarif` turns it into annotations on a pull request — a serializer
rather than an app: no hosting, no OAuth, no webhook. See
[docs/github-actions.md](docs/github-actions.md) for the workflow, including the three settings
that decide whether it works (`fetch-depth: 0`, `--since "$GITHUB_BASE_REF"`, and
`continue-on-error` so `check`'s exit 1 does not kill the upload step).

Levels are a judgement, not a formality: a rewritable site or a lint finding is `warning`,
residue is `note`. Residue is not a defect in your code — it is rwr saying what it could not
reach — and grading it the same as "this can be auto-fixed" would train people to skim past
both. Blind spots with no line to point at arrive as `toolExecutionNotifications` rather than
results, since inventing a location would be inventing evidence.

**`check -j` now says where each rewritable site is.** `changed` carried a per-file count and no
line, which answers "how much" and not "where" — enough for a human reading a terminal, not
enough for an annotation. Each entry now carries the line and column of every site.

## 0.6.0 — 2026-08-22

**A fixture can assert what a rule *reports*, not only what it rewrites.** `residue: N` pins how
many occurrences a rule should be unable to account for — the half of a rename that decides
whether the change is safe to ship, and the half a fixture could previously say nothing about.
Refused on a rule that moves no name, since it would pass at zero forever. A case may assert
several things at once, and all of them are now checked: as an `else if` chain, a case carrying
both `output:` and `residue:` checked only the first, so it looked like it asserted two things
and asserted one.

**`residue` is absent when the question does not apply.** Residue exists only where a rule moves
a name (D7), so an empty list meant two opposite things — "I looked and found nothing left" and
"this rule has no leftovers by construction" — and nothing distinguished them: a count meaning
*not run* reading exactly like a count meaning *clean*. It now has three states, present-with-
entries, present-and-empty, and absent. Reading absent as empty gives "nothing to review", which
is correct; only a consumer asking whether a *rename* is complete needs the difference.

**A rename rewrites `send` when the name is literal, and notices it when it is not.** Two halves
of one shape. `account.send(:display_name)` is as provable as `account.display_name` once the
receiver resolves — the same narrowing decides both — so reporting it was declining work rwr had
already shown it could do safely. `send`, `public_send`, `__send__`, `try` and `try!` are covered,
with symbol or string. A receiver that does not resolve is still reported, never rewritten.

`send("display_#{attr}")` is genuinely invisible, and a report that says nothing about it looks
complete while a class dispatches on names nobody can enumerate. Those sites are now reported as
a new `dynamic` residue context, scoped to the class the rule is about — unscoped they were 12%
of a real report on discourse, scoped they are three entries. Schema is now **5**.

**A rename reaches an override whose parameter list has drifted.** `def display_name(format =
:long)` overriding a zero-arity parent is the ordinary shape of legacy inheritance, and no
pattern could express it — a definition pattern with no parameter list matched only a definition
that had none, and `def foo(*$P)` matched nothing at all, because in a parameter position `*$P`
is a real Ruby rest parameter rather than a sequence placeholder. It now means "with any
parameters", including none, and the rename uses it.

**A constant holding a list of symbols is a reach.** `COLUMNS = %i[display_name email].freeze`,
read back through `public_send`, is the most ordinary dynamic dispatch a legacy exporter has —
and it was dropped, because the symbols are an argument to nothing: the array is `freeze`'s
receiver. Measured on discourse: 8 more residue entries out of 832, and it closes the last
recall gap in the testbed.

**`inside:` and `method:` name one class, by its qualified name.** Lexical nesting is
*namespacing*, not membership — `class Account; class Row` declares `Account::Row`, a different
class that does not inherit from `Account`. Matching any enclosing name meant a rule scoped to
`Account` rewrote code inside `Account::Row` and inside `Billing::Account`; the compact spelling
`class Account::Exporter` had the opposite fault and was seen as plain `Exporter`. Both are
fixed by the same change, and `inside: Billing::Account` now reaches the class it names. A
`class << self` body stays transparent: it opens a context, not a class.

**A rename reaches a method whose body carries `rescue` or `ensure`.** Such a `def` has a
`BeginNode` body rather than a `StatementsNode`, so it never met the body rule and the rename
declined every method that touches I/O — reported as residue, so honest, but declined. Both
halves needed fixing: the matcher binds a body-position metavariable whatever shape the body
has, and the structural diff now recognises the same thing. Without the second, the diff called
the body diverged and re-rendered the whole `def`, and that wider edit swallowed the correct
one — leaving the file unchanged while the run claimed a rewrite and asked to be run again,
forever.

**A rewrite that would collide with an existing local refuses.** Renaming `display_name` to
`full_name` where `full_name` was already a local produced `full_name = full_name if profile?`
— a self-assignment that parses, runs, quietly evaluates to the local's old value, and passes
`verify`'s reparse. It was the only defect here that produced *working* code with changed
behaviour. Scoped per Ruby scope rather than per file: a local in one method does not block a
rewrite in another.

**A rename refuses a file where a refinement of the target is active.** Renaming
`Account#display_name` in a file that says `using AccountRefinements` rewrote the call site;
afterwards `Account#full_name` existed, the refinement still defined `display_name`, and the
call quietly stopped going through the refinement — no error, no failing parse, the refined
behaviour just stopped happening. The refusal is scoped to `using`, not to the refinement's
existence: one nobody activates is inert, so a call really does reach the class and renaming it
is correct.

**Residue reports overrides written with `include`, `prepend`, `extend` and `refine`.** A method
redefined in a module — a concern, a patch, a refinement — was dropped from the account
entirely, because the hierarchy recorded `class X < Y` links and nothing else, and the report
compared scope names literally. In Rails a large share of a model's methods live in concerns, so
this was a whole category rwr was silent about being silent on. Testbed recall went from 37 of
45 to 44.

**A Ruby file that does not parse is now named.** Templates had `templates_skipped`; Ruby that
failed to parse had nothing at all, so a generator template with a `.rb` extension — or any
broken file — vanished with the run still exiting 0. The same blind spot, surfaced in one case
and hidden in the other. Only files that could have contributed are listed: one with no mention
of the name is declined by the prefilter before parsing is attempted. `-j` gains `unparsed` and
the schema is now **4**.

**`class_attribute`, `store_accessor`, `alias_attribute` and `enum` are recognised as defining
methods**, so a symbol handed to one in an unrelated class is no longer reported as a reach into
this one.

**`class << self` no longer confuses instance and class methods.** The definition rule left
singleton context unconstrained and the walk cleared the flag on entry to every method inside a
singleton class, so an instance rename **rewrote a class method's call sites** — injecting a
`NoMethodError` into code the rule had correctly declined to rename — while a class rename
missed the definition entirely. Both directions now behave, and the near-miss is reported rather
than passed over in silence.

**An override in a subclass is reported when it cannot be rewritten.** `subclasses: true` was
honoured by the matcher and ignored by the residue report, so an override whose parameter list
had drifted from its parent's was neither rewritten nor mentioned — exit 0, with the work half
done. It is now named.

**A rename now reaches methods that have a body.** Prism carries a scope's local-variable table
on the node, and rwr compared it as though it were syntax — so `def foo; $B; end` matched only
methods whose locals were identical to the pattern's, which in practice meant methods with no
locals at all. The one-line `method:`/`rename:` form renamed one-liners and silently declined
every method that assigned a variable, reporting its own definition as residue. Nobody writes a
local table, so it is no longer part of equality (D36).

The same fault reached block bodies, where it was quietly costing matches: `xs.reverse.each do
|post| … end` was skipped by `performance/reverse-each` whenever the block assigned anything.
Measured across ~/code/lib/ruby: **+3 sites of 1051, none lost** — strictly more matching, which
is what a correctness fix should look like.

Also: a lone metavariable in a body position now binds the whole body, since a Ruby body holds a
statements sequence and that sequence is one node.

**An ERB edit that cannot be made is refused, not dropped.** The template pass skipped past both
a `plan` refusal and a cross-tag `splice` refusal — no count, no report, no exit code — while
the identical refusal on a `.rb` file was reported and exited 5. "Never silently drop an edit"
is the second first principle. A refused template now keeps its bytes, rather than getting part
of a rule set that could not finish.

**`templates_skipped` means the same thing in text and JSON.** The JSON counted *every* template
as skipped, including ones rwr had parsed structurally — over-claiming a blind spot in the plane
an agent acts on, while the human report had it right.

**`# rwr:ignore <rule-id>` accepts a finding at the site.** Trailing on a line, or leading above
one. It covers the **outermost statement starting on the attached line**, so a directive above a
`def` covers the whole method rather than its signature — rwr has the parse tree, and a
line-scoped directive would leave that on the table. No `disable`/`enable` block form: a
forgotten terminator silently suppresses the rest of a file, which is the blind spot this tool
exists to refuse.

A reason may follow `--`: `# rwr:ignore style/no-sleep -- flaky in CI`. Rule ids are required. A
bare `# rwr:ignore` is reported as malformed and suppresses nothing,
because a blanket ignore is one no staleness check can audit. A directive naming a rule outside
the current run is left alone.

**Suppressions report themselves, unconditionally.** How many findings were accepted, and which
directives have nothing left to accept, print on every run and appear in `-j` — a mechanism that
can silence a run must never be able to silence itself. Stale directives are reported but do not
set the exit code: their finding is already gone, so what remains is tidying.

`rewrite` honours directives identically to `check`, since `check` is its preview.

**`name_not:` excludes identifiers.** `where:` could say `name: [a, b]` but had no negation, so
a rule that over-matched on common tokens had nowhere to say so. Asymmetric with `name:` on
purpose: `name:` fails a capture with no identifier, `name_not:` passes one -- nothing that is
not an identifier can be one of the excluded ones, and widening on missing data would be a
guess. `name:` and `name_not:` on the same capture is refused, since an allowlist already says
which names count.

**`-e` says which constraint declined a site.** The flag's own help had promised this since it
shipped and it produced silence: a site rejected by `type: Widget` printed nothing at all. The
matcher had the answer and discarded it once rebinding was exhausted. Scoped to a line, this is
the rule-authoring loop:

```
$ rwr check rule.yml app.rb:5 -e
app.rb:5:1: t/widget: matched, then declined
  $R bound `g` -- resolved to Gadget, not Widget
```

Three cases that were one silence are now three answers: a receiver that **resolved to the
wrong class**, one that **did not resolve at all** (receiver narrowing is conservative, and this
may not be fixable by editing the rule), and one that resolved correctly but as the other of
instance/class than the rule means.

A rule *bug* — a constraint naming a capture the pattern never binds, a `contains:` that failed
to prepare — no longer reports as a scope miss. It said `WrongScope`, which sent an author
looking at their `scope:` for a typo'd `where:` key.

Report schema is **3**: `check -j -e` carries a `rejections` array with `capture`, `constraint`,
`detail` and `bound`. Absent without `-e`, since nobody asking is not the same as nothing being
declined. Rejections stay behind the flag deliberately — they describe sites a rule *correctly*
refused, which is debugging detail, not a blind spot; the account of what rwr could not see
stays unconditional.

**`rwr test` runs a rule's own fixtures.** A rule file may carry `tests:` -- an input snippet
plus `output:`, `unchanged: true`, or `finds: N` -- and `rwr test rule.yml` (or a directory, or
a built-in name) checks them. It exits 1 on a failure with a diff, so a custom rule can be
pinned in CI and upgrading rwr cannot quietly change what it does to real code.

A case that asserts nothing is refused rather than passing: `input:` alone, `output:` with
`unchanged:`, and `finds:` on a rule that rewrites are all exit 3. A snippet that does not
parse **fails** rather than being skipped the way `check` skips an unparseable file -- the
commonest fixture bug is a typo'd snippet, and skipping it would pass every negative assertion
vacuously. A rule set declaring no fixtures at all exits 2 rather than reporting a green
nothing.

**A `contains:` rule now reaches templates from any position in a set.** The ERB pass built
every rule's criteria from the *first* rule's sub-pattern map, so a set whose second rule used
`contains:` silently matched nothing in `.erb` files -- while the identical rule matched the
identical code in a `.rb` file, and matched fine as a set of one. Exit 0, no diagnostic.

**`--diff` no longer eats a path.** It took an optional revision, so `rwr check all --diff app/`
built the range `app/...` and failed inside git. `--diff` now takes **no value** and the new
`--since REV` requires one, so no token's role depends on what it looks like. `--diff main`
becomes an error naming `--since main`. Together — `--since main --diff` — they mean the merge
base against the working tree, which is what this branch introduces *including* what you have
not committed; neither flag said that before.

**`--diff` sees brand-new files.** `git diff` cannot see a file git is not tracking, so an
untracked file full of violations reported as a clean tree — the pre-commit case failing exactly
when the change is largest. Untracked files are now in scope.

**A path that does not exist is an error.** `rwr check all app/typo` exited 0 and reported a
clean tree; in CI that is a green gate that checked nothing. It is now exit 2.

**`PATH:N` and `PATH:N-M` scope a run to those lines**, the `file:line` rwr already prints, so
an output line pastes back in as an input.

**Shell completions**: `rwr --completions` prints a script for the shell you are in, or
`rwr --completions zsh` names one. `clap_complete` had been a dependency since the first
commit without ever being called.

## 0.5.0 — 2026-08-21

**A `contains:` pattern YAML truncated now refuses loudly.** Inside a flow mapping,
`{ contains: log($A, $B) }` arrives as `log($A` — the comma belongs to YAML. That pattern
failed to prepare and the failure was being swallowed, leaving a rule that ran clean and
matched nothing. It exits 3 and names the cause. A constraint that cannot be built must not
degrade into one that is never satisfied.

**Stale comments are reported.** A rename left `# Returns the display_name` behind and rwr
said nothing — comments are not in Prism's tree, so neither the matcher nor the residue pass
saw them. They now have a pass of their own, scoped by position so an unrelated class's
prose stays out of the report.

They are still never *matched* (that is the whole thesis: `rwr 'return nil'` finds 22 sites
on rails where ripgrep reports 40) and never *rewritten*, because `# See also #display_name
on Company` is about a different class and nothing in the prose says so (D67).

**Deletion.** `rwr rewrite 'def legacy; $B; end' -d` removes a definition — along with the
doc comment written above it, its line, and one of the blank lines that separated it, so the
survivors keep their spacing. `-r ''` and `rewrite: ''` mean the same thing.

A deletion whose match does not occupy whole lines of its own is **refused**: removing
`a.name` from `x = a.name` would leave `x = `, which swallows the line below and still
parses (D66).

**ERB templates are parsed, matched and rewritten.** Their tags are stitched into one Ruby
program — 95% of real templates parse that way — so a rename reaches inside a view and leaves
every byte of HTML where it was. An edit spanning two tags is refused, since those bytes are
not Ruby. A template that does not stitch falls back to the text search, which says it is
weaker. On discourse 114 of 124 templates parse; a rename of `User#name` finds 53 occurrences
by parsing against 49 by text (D65).

**`contains:` — a constraint that relates a sub-pattern to the outer match.** A pattern
matches a shape; this says "and somewhere inside it, this", with shared metavariables
required to refer to the same thing:

```yaml
match: $R.each { |$X| $B }
where:
  $B: { contains: $X.$ASSOC.$FIELD }
```

It ships `performance/possible-n-plus-one`, a lint that narrows discourse's 637 `each`/`map`
blocks to 51 candidates. It flags the N+1 *shape* and cannot see whether the relation was
eager-loaded, which its description says (D64).

**Templates are searched, not just counted.** rwr cannot parse `.erb`/`.haml`, so a rename
used to say "356 template file(s) were not searched" and stop. It now searches them for the
name at whole-identifier boundaries and reports what it finds as its own class — grep-grade
evidence, labelled as weaker than anything parsed. On mastodon a rename of `User#name` finds
145 parsed occurrences and 194 more in templates, so over half the account was invisible.

**Rules can lint without rewriting.** A rule with no `rewrite:` is a *finding*: it reports
its matches with its `description` and proposes no edit. Findings make `check` exit 1 like
edits do, since a lint that exits 0 gates nothing. Ships as `performance/relation-size`,
because `.size` on a relation is `count` unloaded and `length` loaded and only the caller
knows which was meant.

**Fixed: residue reported against rules that move no name.** `gsub` → `tr` is shaped exactly
like a rename — a literal name applied to metavariables — but `String#gsub` still exists
afterwards, so every `.gsub` the rule declined to rewrite is fine. They were being listed as
"could not account for", which is a false claim. Residue now applies only where the rule set
rewrites a *definition*, because that is the only way a name moves.

**Fixed: residue now names the rule it belongs to**, and each rule scopes by its own class.
An unlabelled block after several rules fired left the reader guessing, and a pack of two
renames reported everything against the first one's class and dropped the second's entirely.

**The template gap is a warning, not a footnote.** rwr cannot read `.erb`/`.haml`, so a
rename *under-reports* there — a call site in a view is missing from the account rather than
listed. That is the dangerous direction, and the message now says so.

**Five ActiveRecord performance rules**: `exists` (`where(...).count > 0` → `exists?`),
`find-by`, `pluck`, and `relation-count` (`to_a.size` → `count`). All held back as unsafe
with their caveats, since the pattern carries a tell rather than a proof.

**`T::Struct` field declarations feed receiver narrowing.** `const :name, String` states a
type with no `sig` anywhere, and rwr was not reading it — 45,068 sites on a Sorbet monolith,
a third again as many as its `sig` blocks. The signature prefilter now looks for `T::` as
well, since a struct of pure field declarations contains no `sig` at all; it costs about
10 ms on a codebase with no Sorbet. graph_weaver went from 79 signatures to 122.

## 0.4.0 — 2026-08-21

**The shipped pack runs 42% faster** — 970 ms to 565 ms over discourse's 11,006 files — from
deleting redundant work rather than anything clever. Every candidate file used to be reparsed
once per rule even when no rule had changed anything (~85 ms per added rule); every rule
walked every file the *set's* literals wanted, rather than checking its own; and each file
was copied once too often and resolved with a syscall needed only under `--diff` (D63).

**Residue reporting had two defects that a purpose-built testbed found immediately.** It was
computed only for files rwr had already *changed*, so a file that is nothing but dynamic
reaches — a serializer full of `delegate` and `validates` — was never looked at; and the
report was scoped to the target class, which discards exactly those reaches, since a
delegation lives in a different class from the method it names. Recall on the testbed went
from 2 of 7 to **7 of 7** (Q1).

**Residue now appears in `-j`/`-J` output.** It was text-only, so an agent — which the skill
tells to use `-j` — got the edits with no account of what they missed.

**Breaking: `-j` emits a document, not a list.** `check`/`rewrite` produce
`{schema, rwr_version, changed, residue, templates_skipped}` and `find` produces
`{schema, rwr_version, matches}`, where both previously produced a bare array. `schema` is
2; 1 was the array. `-J` is unchanged — a row per line, since a stream and a document are
different things.

**Less noise in the report.** A symbol that is a hash key is not a method reach (57% of a
15,587-entry report on discourse was keyword-argument keys), and neither is `attr_reader
:name` in an unrelated class, which defines that class's own method.

**Honest degradation on a common identifier.** A report too long to read says so and says
where to start, instead of advising you to narrow a rule whose whole point is completeness.

## 0.3.0 — 2026-08-21

**A rename across two classes now warns.** `Account#display_name` and `Company#display_name`
are different methods; a rule with no `type:` constraint renamed both at exit 0, and nothing
in the tool noticed — there is no conflict to detect, so the refusal contract never applied.
A warning rather than a refusal, because a repo-wide rename is legitimate and refusing it
would teach people to disable the check. Saying which class you meant silences it (Q10).

**`.rb` is not the whole language.** `.rake`, `.ru`, `.gemspec`, `.jbuilder`, `Rakefile`,
`Gemfile`, `Vagrantfile` and friends are searched now. Discourse keeps 11,854 lines of Ruby
in files rwr walked past — a rename silently skipped them, and the residue report claimed
completeness without having read them.

**Reports say what they did not read.** ERB and Haml embed Ruby that rwr does not parse, and
a Rails app keeps a large share of its call sites there. Any report making a completeness
claim now names the count of template files it skipped (Q11).

**Sorbet signatures resolve chained receivers.** Where a repository has `sig { returns(X) }`,
rwr reads it as a return type, so `parser.document.name` narrows by `type:` — the case D61
measured as unreachable from syntax alone. It needs no Sorbet, no RBI parser and no new file
format: a signature is ordinary Ruby, already in the tree rwr parses. `T.untyped`, `T.any`
and `void` yield nothing rather than a guess; `T.nilable(X)` yields X; `T::Array[X]` yields
Array. A repository with no signatures is unaffected and pays nothing measurable.

**Constructor chains resolve their receiver.** `Widget.new.display_name` now narrows by
`type: Widget`, and identity methods (`freeze`, `dup`, `clone`, `itself`, `tap`) pass a type
through, so `Widget.new.dup.display_name` resolves too. Anything else chained stays
unresolved and is reported as residue — see D61 for the measurements that drew that line.

**The hold-back notices are one line each.** The count of rules held back — unsafe, or
needing a newer Ruby — is still unconditional, since a rule that did not run must never look
like a rule that found nothing. The per-rule reasons moved behind `-e/--explain`: six lines
of stderr on every pre-commit run is how a report trains people to stop reading it.

## 0.2.0 — 2026-08-21

**`--diff` scopes a run to the lines a change touched**, so `check` can gate a pull request
on a codebase that has never run it — three new sites fail, two thousand pre-existing ones do
not. Bare `--diff` is the uncommitted work; `--diff main` is `main...HEAD`, the change this
branch introduces rather than every way it differs from main's tip. Works with `find`,
`check` and `rewrite`.

**Rules declare the Ruby version their output needs, and are held back when the codebase is
older.** `{foo:}` is a syntax error before 3.1 and `filter_map` does not exist before 2.7 —
and `verify` cannot catch either, because Prism parses modern Ruby and the output is valid
*there*. The version is read from `.ruby-version`, a Gemfile `ruby` line, or a gemspec's
`required_ruby_version`; `--ruby X.Y` overrides. An undetected version holds the rules back
rather than assuming the newest (Q6, now closed).

**A Claude skill**, at `claude/rwr-skill.md`, teaching an agent to drive rwr — the three
verbs, metavariable syntax, the `where:` predicates, the built-in pack, and what each exit
code means. `claude/INSTALL.md` covers installing it. It ships through the private
`rwr@myclaude` plugin until the tool has real mileage.

**`rwr-phase0` refuses instead of reporting a clean nothing.** An unrecognised option was
taken as a path, and any path that was not a directory — a quoted `~` the shell never
expanded, a typo, a file — was filtered away in silence. All three produced a valid-looking
report with `"repos": []` and no diagnostic. Each now names what was wrong and exits 2.

The report itself accounts for what it walked: `files` counts files walked (it counted files
*read*, so an unreadable file shrank the denominator invisibly), alongside `files_measured`,
`files_unreadable`, and `hot_names_omitted`/`hot_names_min_sites` for the two caps `hot_names`
applies. `schema` is now 2. A repo given as `.` reports its own directory name rather than the
`corpus` fallback.

**A built-in rule pack — ten rules, compiled into the binary.**

```sh
rwr check all app/                 # every safe rule
rwr check performance app/         # one family
rwr check style/return-nil app/    # one rule
```

It works from any directory, since `cargo install` copies the binary and nothing else. A
directory of your own rules is selected the same way, and a real path wins over a built-in
name. A run reports which rule accounted for what: a single total across ten rules is not a
reviewable answer.

`style` covers `return-nil`, `hash-shorthand`, `redundant-self-assign` and
`sorted-constant-array`; `performance` covers `detect`, `count`, `filter-map`, `sum`,
`reverse-each` and `string-replacement` (`gsub` → `tr`).

**Rules that can change behaviour say so, and are held back by default.** A rule may carry
`unsafe: <reason>` — `inject(:+)` returns nil for an empty collection where `sum` returns 0;
`select` on an ActiveRecord relation names columns rather than filtering rows. Those need
`--unsafe`, the run reports how many it skipped and why, and the reason prints next to the
diff when the rule fires. There are no per-rule options: a rule is four lines of YAML, so
the rule *is* the option (D57).

**Two new `where:` predicates.** `is:` constrains a capture's node kind and `length:` its
literal content in characters — together they are what makes `gsub` → `tr` safe rather than
plausible, since `tr` maps character by character. `is: constant` also picks the placeholder
casing, which is what lets a pattern reach `FOO = [...]` at all: before, `$C = [...]`
silently meant a *local* assignment, since both casings parse.

**Minimal diffs now survive sequence placeholders.** Any rule spelled with `*$REST` or
`**$REST` fell through to whole-node replacement, so hash shorthand returned multiline
hashes on a single line with their trailing commas removed. It now edits the one pair that
changed and leaves the layout alone (D56).

**Residue is reported for name-anchored rules only, as D7 always said.** A rule about a
*shape* — `select { }.first` -> `detect { }` — anchored on the chain's method names and
reported every `.first` in the repo. On Discourse that was 3,752 occurrences, which buried
the output. A rename still reports; the account of blind spots was never meant to be a
concordance of common method names.

**The `edits` field in JSON output is now `sites`, and counts differently.** It
had reported edits, and a rewrite that changes shape emits several edits for one
place a reader sees in the diff — `select { }.first` → `detect { }` counted as
two. It now counts matched sites.

## 0.1.0 - 2026-08-21

First working release. `find`, `check` and `rewrite` all do real work.

**Structural matching.** Patterns are Ruby source with `$METAVARS`; comments,
strings and heredoc bodies are not code. On rails, `rwr 'return nil'` finds 22
sites where ripgrep reports 40.

**Receiver narrowing.** `method: Account#display_name` renames the definition, a
subclass override, explicit-receiver calls and implicit-self calls -- and leaves
`Company#display_name` and `Account.display_name` alone, because those are
different methods.

**Residue reporting.** Every occurrence a rule could not account for is
reported and classified, so a rename that would silently break
`attr_accessor :display_name` says so.

**Minimal diffs.** Only what changed moves; layout, block spelling and heredocs
survive.

**Refusal.** Ambiguity produces a diagnostic and zero edits. Exit codes
distinguish retryable from terminal, and `check` inverts polarity so a clean
tree does not block a commit.

`--profile` reports where the time went. `rwr-phase0` emits shareable JSON
aggregates for codebases that cannot leave their machine.

## 0.0.1 - 2026-08-20

Namespace placeholder. No functionality.
