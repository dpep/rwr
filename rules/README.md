# The shipped rule pack

The pack is compiled into the binary, so it works from any directory:

```sh
rwr check all                   # every safe rule, read-only
rwr check performance           # one family
rwr check slop                  # an opt-in family, which `all` leaves out
rwr check webmock spec/         # another: WebMock stub cleanup
rwr check style/return-nil      # one rule
rwr rewrite all app/ --unsafe   # apply, including the rules with caveats
```

A real path always wins over a built-in name, so `rwr check performance` reads
your own `./performance` directory if you have one. Pointing at a directory of
your own rules works the same way — a pack *is* a directory.

Rules apply in path order, each seeing the previous one's output, and the run
reports which rule accounted for what. A rule's id defaults to its path within
the pack; an `id:` key overrides it.

## Safety, and why there are no per-rule options

RuboCop configures a cop because a cop is code you cannot edit. An rwr rule is
four lines of YAML — the rule **is** the option. There is no `EnforcedStyle` to
misread, because a rule encodes its direction outright; if you want the other
direction, copy the file and swap `match` with `rewrite`.

What does need saying is **when a rewrite can change behaviour**, and Ruby being
dynamically typed, most interesting ones can:

```yaml
unsafe: >-
  `inject(:+)` returns nil for an empty collection; `sum` returns 0.
```

Present means unsafe, and the value is the reason — there is no boolean to set
without saying what for. Those rules are held back unless you pass `--unsafe`,
the run says how many were held back and why, and when one does fire its reason
is printed after the run, in an `unsafe rule(s) applied:` block. RuboCop
carries the same information as
`SafeAutoCorrect: false`, in a config file nobody reads at the moment of the
edit.

**`unsafe:` names a runtime behaviour change, and nothing else.** Every reason in
the pack finishes the sentence "your program will do this instead" — a nil where
a zero was, a different method on a non-relation, `^` turning special. Not "the
result is a little weaker", not "read it before you run it". `rspec/be-empty`
ships plain for this reason: `eq([])` pins the type where `be_empty` does not, so
the assertion gets weaker, but no input makes Ruby behave differently. That
caveat lives in the rule's `description:`, which rides along to `-j` and the
pull-request comment.

The distinction is load-bearing because `--unsafe` is all-or-nothing. Every rule
marked for a softer reason taxes the person who wanted one specific rewrite, and
a flag holding back a dozen rules for two different kinds of reason stops
discriminating and becomes a reflex.

## Safe by design

`rwr rewrite all app/` should be something you can run unattended. Not "run it
and review carefully" — *unattended*, on a codebase you have not read, the way
you would run a formatter. That is the design constraint the pack is built to,
and it decides what goes in it.

Safety comes from a rule not being in the default set, never from a warning
attached to one. A warning is a request for vigilance, and vigilance does not
scale to ten thousand call sites; that is the house principle "make unsafe
operations unrepresentable", applied to the pack rather than to the API. So the
question for a candidate is not "is this usually right" — most rewrites are
usually right — but:

**Is there an input for which the rewrite makes Ruby do something else?** Write
it down and run it. If there is none, the rule ships plain, and running it needs
no judgement from anyone. `style/return-nil`, `style/inverse-any`,
`rspec/redundant-stub-return`.

**If there is, can you name it?** A rewrite whose behaviour change can be said in
one sentence a reader can check against their code ships under `unsafe:`: held
back unless `--unsafe`, its reason printed when it fires. That holds whether the
change is loud or silent, and whether the rewrite buys speed (`sum`, `exists?`)
or only tidiness (the `webmock` family). The disclosure is the safeguard, not the
size of the gain. `--unsafe` is still a seam rather than a setting: where a
`type:` receiver or a `scope:` can narrow a rule until the change cannot happen,
narrow it.

**Disclosure does not fix a rule that is usually wrong.** A rule wrong at a high
rate has a precision problem, and a caveat printed at every site is a caveat
nobody reads: `performance/pluck`'s receivers name something other than a column
at about a third of its sites, so it stays a lint. A rule with no true positives
is deleted, whatever it could disclose.

The pack is therefore smaller than the set of rewrites that are usually right,
deliberately. Usually-right is what your own rules directory is for, where you
know the receivers and you are choosing to run it — a directory *is* a pack, so
a hand-rolled rule is a first-class one.

## The ActiveRecord rules

`exists`, `find-by`, `pluck` and `relation-count` all assume their receiver is
an ActiveRecord relation, and say so. The pattern carries a *tell* rather than a
proof — `where(...)` and `to_a` are rare on anything else — which is precisely
what `unsafe:` is for.

Turn the tell into a proof where the receiver resolves:

```yaml
where:
  $R: { type: ApplicationRecord, subclasses: true, kind: class }
```

That narrows to constants rwr can trace to your model base class. It also means
the rule stops firing on `company.employees.where(...)`, whose receiver rwr
cannot resolve — under-matching, reported as nothing, which is the safe
direction.

The narrowing that makes several of these safe is a `where:` receiver type — an
`ActiveRecord::Relation` is the whole problem with the `select` rules, and rwr
can rule it out where it can resolve the receiver. Add a `type:` constraint when
running these over a Rails app, and read the residue report for the sites it
could not resolve.

## The rspec rules

Spec idioms, and the one family whose name is also a *scope*: a rule constrains
the tree, never the path, so point it at your specs.

```sh
rwr check rspec spec/
```

Both shapes it looks for are effectively spec-only — `and_return` reached from a
`receive`, and `expect(...).to eq([])` — so a whole-tree run is unlikely to find
anything in `app/`. Naming the directory is still the honest way to say what you
meant, and it is faster.

`redundant-stub-return` matches through the chain rather than at a fixed
position, so `receive(:x).with(1).and_return(nil)` is covered and
`and_return(nil, 1)` — a *queue* of return values, a different node — is not.

## Excluding a type, and why it is not the mirror of `name_not:`

`type_not:` takes a list of classes and means *resolves, and to none of these*.

```yaml
where:
  $X: { type_not: [TrueClass, FalseClass, Boolean] }
```

The second half of that sentence is the whole design. `name_not:` **passes** when
the capture has no identifier at all, because nothing that is not an identifier
can be one of the excluded ones. A type exclusion cannot inherit that: `type:`
under-matches when it cannot resolve a receiver, which is the safe direction, and
a negation that passed on missing data would *widen* — every receiver rwr cannot
see would sail straight through a guard written to stop it. So an unresolved
receiver **fails** an exclusion, and narrowing still only ever narrows.

Descent is always honoured and there is no flag for it. "Not an
`ActiveRecord::Base`" plainly means not an `Account` either, and there is no
reading of an exclusion where admitting the subclass is what the author wanted.

`Boolean` sits beside the two real classes because `T::Boolean` is a constant
path and resolves by its last segment, so a Sorbet signature returning one
arrives under that name rather than as the pair it aliases.

**It fires only where the type resolves**, which today means a signature. `-e`
distinguishes the two failures, and the difference decides what you do next:

```
$X bound `flag`     -- resolved to Boolean, excluded by `type_not: [...]`
$X bound `account`  -- receiver did not resolve; `type_not: [...]` needs a receiver rwr can resolve
```

The first is the constraint working. The second is a gap in what rwr can see,
and is closed by writing a signature — not by loosening the rule.

## Writing a constraint: block or flow

Both of these mean the same thing, and the inline one usually reads better:

```yaml
where:
  $SEL: { name: [select, find_all] }        # flow — YAML's inline mapping
  $R:
    type: Array                              # block — indented lines
```

**The flow form has one trap.** Inside `{ ... }`, the characters `,` `{` `}` `[`
and `]` belong to YAML, so a pattern containing any of them gets cut short:

```yaml
$A: { contains: log($X, $Y) }     # YAML sees `log($X` — broken
$A: { contains: "log($X, $Y)" }   # quoted — fine
$A:
  contains: log($X, $Y)           # block — fine
```

rwr refuses loudly when a pattern arrives truncated, rather than running a rule
that quietly matches nothing. `$` and `.` are ordinary characters to YAML, so
`{ contains: $X.$ASSOC.$FIELD }` needs no quotes at all.

## Reordering a captured run: sequence transforms

`*$ITEMS` captures a *run* of elements rather than one node, and a suffix in the
template reorders that run:

```yaml
match: $C = [*$ITEMS]
where:
  $C: { is: constant }
rewrite: $C = [*$ITEMS.sort]
```

```ruby
PERMS = [:zebra, :apple]    ->    PERMS = [:apple, :zebra]
```

Three exist, and the set is closed:

| suffix | |
|---|---|
| `.sort` | alphabetise, by each element's own source text |
| `.uniq` | drop repeats, keeping the first |
| `.reverse` | reverse the run |

**A suffix rwr does not recognise is refused, not emitted.** `*$ITEMS.srot` would
otherwise write `items.srot` into your source, which parses and means something
else — the silent wrong rewrite this tool exists to avoid. The refusal names the
suffix and the run makes no edits.

Comments travel with the element on their line, so reordering carries them along.
An element sharing a line with a comment that could describe either neighbour is
**refused** rather than guessed at, because there is no way to tell which element
the comment is about.

The pack ships no rule that uses this. The obvious one — alphabetising a constant
array — is a rewrite that risks behaviour for tidiness, and by the standard above
that belongs in your own directory rather than in a pack run unattended. It is
four lines, and they are the four above.

## Lints: rules that flag without rewriting

A rule with no `rewrite:` is a **finding**. It reports its matches with its
`description` and proposes nothing:

```yaml
description: '`.size` on a relation queries when unloaded and counts in memory when loaded.'
match: $R.where($C).size
```

```
1 finding(s), no edit proposed:

  performance/relation-size — `.size` on a relation queries when unloaded…
    app/models/company.rb:14:5: total = Company.where(active: true).size
```

Findings make `check` exit 1, like edits do — a lint that exits 0 gates nothing.
A [review rule](#review-rules-worth-a-look-not-necessarily-wrong) is the
exception.
`rewrite` reports them and writes nothing for them.

This is for shapes where the right answer depends on something rwr cannot see.
`.size` on a relation is `count` unloaded and `length` loaded, and only the
caller knows which was meant; proposing either would be guessing.

## Review rules: worth a look, not necessarily wrong

Some shapes hide a real bug often enough to read and not often enough to gate
on. A lint that fails the build on them gets turned off, taking its true
positives with it. Such a rule says so, and says what to check:

```yaml
review: >-
  Real when the rescued call can fail for a reason nobody meant to allow: a
  typo, a nil receiver, a missing method. Look at the call, not the rescue.
```

Present means review, and the value is the reason, as with `unsafe:`. Its
findings print in their own block under that reason, carry it in `-j` as
`review`, and do not make `check` exit 1; a plain finding in the same run still
does. **The reason is the rule's whole value**: a person or an agent reading one
finding must be able to tell from it whether this one is real. "Might be a bug"
is not a reason; "real when the rescued call can raise something other than the
`Errno` it was written for" is.

A review rule proposes no edit, and `review:` with `rewrite:` is refused at
load: a review finding is a question, and a rewrite would be its answer.

## Opt-in families: `slop`

`all` is the set you can run without choosing. A family whose findings are
worth having but not worth imposing opts out of it with an `OPTIONAL` file in
its directory, and runs only when named:

```sh
rwr check slop app/
```

`all` does not pretend such a family is absent: it says `slop` is opt-in and was
not run, the same way it reports unsafe rules held back. Under `-j`/`-J` the
document lists the families it left out under `opt_in_skipped`. `rwr test all` still
runs every family's fixtures, since a fixture tests what a rule does rather than
whether a run includes it.

The marker belongs to the family rather than to its rules because the choice is
about the family: a half-optional family is not a thing to want. It is a file
rather than a key so that adding a rule to the family cannot forget it.

`slop` flags shapes generated code produces and careful code rarely does. Each
rule is held to precision on real codebases rather than to its fixtures, because
a lint that cries wolf gets turned off and takes the family with it; a shape
that mature code writes on purpose does not belong here, however often it hides
a bug.

Opt-in and [review](#review-rules-worth-a-look-not-necessarily-wrong) are
separate choices, and `slop` makes both: its rules are review rules, so their
findings print with what makes one real and do not fail `check`.

### Precision, measured

Hand-checked on discourse, mastodon and rails, 2026-12-05. Each finding is
*real* (what the rule's reason says to look for is there), *defensible* (a
deliberate choice) or *false* (the advice is wrong for it). "Before" is the rule
as first written, sampled at 30; "after" is every finding.

| rule | before | after |
|---|---|---|
| `swallowed-rescue` | 199 findings; 4 real, 26 defensible, 0 false | 31 findings; 5 real, 26 defensible, 0 false |
| `rescue-nil` | 151; 2, 28, 0 | dropped (24 when narrowed; 0, 24, 0) |
| `fetch-nil-default` | 37; 3, 23, 4 | dropped (16 if narrowable; 0, 11, 5) |

Re-measured after `.` stopped matching `&.`, every finding hand-checked, 2026-12-05:

| rule | outside tests and `ensure` | everywhere |
|---|---|---|
| `rescue-nil` | 24; 0 real, 24 defensible, 0 false | 151 (125 in test files) |
| `fetch-nil-default`, `.fetch` only | 16 excluding `ENV`; 0, 11, 5 | 63; 0, 58, 5 |

`swallowed-rescue`'s five real findings are one mistake, `file.unlind` pasted
into five import scripts, each inside `rescue StandardError; nil`. The rule as
first written found them among 199; narrowing to a single no-argument call on a
receiver, and leaving out `close`, `unlink`, `delete`, `finish` and `kill`,
keeps all five and drops what was most of the noise: parse-or-nil around a call
with arguments (`URI.parse(raw)`), multi-statement best-effort steps, and
cleanup. What remains defensible is a receiver that may be nil or a call doing
I/O, which the reason tells a reader how to recognise.

## Opt-in families: `webmock`

Tidies [WebMock](https://github.com/bblimke/webmock) response stubs, in step
with WebMock's own cleanup
([#1149](https://github.com/bblimke/webmock/pull/1149),
[#1150](https://github.com/bblimke/webmock/pull/1150),
[#1151](https://github.com/bblimke/webmock/pull/1151),
[#1152](https://github.com/bblimke/webmock/pull/1152)). **Needs webmock >=
3.19**, the first release whose `to_return_json` encodes a hash body. Point it
at your specs:

```sh
rwr check webmock spec/
```

It is opt-in because it rewrites stubs in specs, and specs are where a response
that changed shape fails a test, or passes one, for the wrong reason. The safe
rules are held to "no client can tell": each before/after pair has been run
through real WebMock (3.19.0, 3.26.2, 3.34.0), comparing status, body, body
frozenness, headers in order, Faraday's JSON middleware and what an
`after_request` callback sees.

| rule | does | safety |
|---|---|---|
| `default-keys` | drops `status: 200` and `body: nil`, and `headers: {}` from `to_return_json` | safe |
| `encode-json` | `to_return(body: {...}.to_json, headers: {CT})` to `to_return_json`, a hash or array literal, Content-Type the only header | safe |
| `default-body` | drops `body: ""` | unsafe: a frozen body becomes a fresh one |
| `default-headers` | drops `headers: {}` from `to_return` | unsafe: `after_request` sees nil, not `{}` |
| `json-content-type` | the JSON conversion with no Content-Type, or with other headers | unsafe: adds `application/json`, which changes what HTTParty and Faraday parse |
| `default-response` | deletes a `to_return` whose every key is a default, on a bare `stub_request(...)`, as the last link | unsafe: a stub kept and given responses later now answers with them first |
| `sequence-default-response` | flags the all-default `to_return` calls `default-response` leaves | review |
| `empty-to-return` | deletes a bare `to_return` / `to_return([])` that is the last link | unsafe: a request that raised now gets the response before it, or a 200 |
| `empty-to-return-in-chain` | flags a bare `to_return` with something called on it | finding |
| `empty-to-return-json` | flags bare `to_return_json` | finding |

A rule that drops a key never drops the last one: a bare `to_return` raises
NoMethodError when a request reaches it. Bodies must be literals because
`to_return_json` passes a String through unencoded, so `payload.to_json` cannot
be converted when `payload` might be one.

**Deleting a whole `to_return` reads the chain.** A `to_return` adds to the
stub's response sequence, so `to_return(status: 200).then.to_return(status: 500)`
answers 200 then 500, and without the first call 500 every time. The deleting
rules use [`last_link: true`](../docs/writing-rules.md#last_link), so nothing
called after the `to_return` is lost, and `default-response` also requires the
receiver to be a bare `stub_request(...)` (optionally `.with(...)`), so nothing
came before it. What the chain cannot show is a stub kept in a variable and
extended in another statement; that is `default-response`'s `unsafe:` reason.

Sites on the specs of discourse and mastodon (both on webmock 3.26.2),
2026-12-09; safe rules from a run without `--unsafe`, the rest with it:

| rule | discourse | mastodon |
|---|---|---|
| `default-keys` | 361 | 92 |
| `encode-json` | 0 | 5 |
| `default-body` | 94 | 11 |
| `default-headers` | 55 | 5 |
| `json-content-type` | 34 | 3 |
| `default-response` | 58 | 28 |
| `sequence-default-response` (review) | 3 | 1 |
| `empty-to-return`, `-in-chain`, `-json` | 0 | 0 |

The four `default-response` leaves are all `.with { |req| ... }` receivers: a
request matcher written as a block, which the rule does not spell out. None of
the 86 sites it deletes is a stub extended later.

## What is not here, and why

**`slop/rescue-nil` (`x rescue nil`).** All 151 findings were in rails:
discourse and mastodon run RuboCop's `Style/RescueModifier`, which already
rejects every rescue modifier. 125 are in test files, and leaving those out is
the caller's scope (`rwr check slop app/ lib/`), since a rule constrains the
tree, never the path. Of the 26 left, 2 sit in an `ensure`; the other 24 are
all deliberate: parse-or-nil (`Time.httpdate(since)`, `DateTime.parse(value)`),
coercion (`value.to_i`) and releasing a resource (`@raw_connection&.close`,
`Dir.delete(dir)`). A negative scope (`not_inside: ensure`) would remove 2 of
26 findings and none of the noise, so it was not added.

**`slop/fetch-nil-default` (`h.fetch(k, nil)`).** The advice, "drop the default
if the key is required, use `[]` if it is optional", is wrong on a hash with a
default or default proc, where `[]` returns the default and changes the result,
and that cannot be seen syntactically. Behind `&.`, `fetch(k, nil)` is the
readable spelling of `&.[](k)`; a pattern's `.` no longer matches `&.`, so the
rule can leave those out. What remains is still not worth reading: 63 findings,
none with a required key. 47 are mastodon's `ENV.fetch(k, nil)`, which RuboCop's
`Style/FetchEnvVar` asks for. Of the other 16, 11 are optional keys
(`options.fetch(:separator, nil)`) and 5 are false (four tests of `fetch`
itself, and `attribute_types`, a hash with a default proc). A rewrite to
`key?(k) ? h[k] : nil` means the same but is longer and evaluates the receiver
twice, so there is nothing to propose either.

**`if !x` → `unless x`.** An `IfNode` and an `UnlessNode` are different kinds,
so the structural diff cannot align them and falls back to re-rendering the
whole statement — which collapses a multiline body onto one line and inserts a
`then`. A rewrite that produces a worse diff than its input does not ship, even
though it matches correctly. It becomes available if the diff learns
correspondence across node kinds.

**Layout.** Indentation, alignment and trailing commas are presentation, and
rwr does not own style (D34, D53).

**N+1 detection.** Association access inside an `each`/`map` block with no
`includes` upstream is a real and valuable thing to flag, and rwr cannot express
it. A pattern matches a *shape*; there is no way to say "this block contains
that call somewhere inside it", and the `includes` it would need to look for is
usually in another method entirely. A version narrow enough to write would miss
most real N+1s and a version broad enough to catch them would flag every block.
The lint mechanism above is now in place for when the matcher can express
containment.
