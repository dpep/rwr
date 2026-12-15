# Decisions

ADR-lite. Each entry records what was decided, why, and **what would reverse it** — so we
argue with evidence rather than relitigating from memory.

---

## D1 — Parser: Prism, not tree-sitter
**Decided.** Official [`ruby-prism`](https://crates.io/crates/ruby-prism) Rust bindings.

Prism is the Ruby parser and tracks CRuby by construction; the tree-sitter Ruby grammar is
a community reimplementation that lags new syntax. Decisive factor: tree-sitter's error
recovery silently produces a plausible-but-wrong tree, which is incompatible with a
"never silently guess" product. tree-sitter's incremental parsing is an editor
keystroke-latency feature this architecture never consumes.

*Reverses if:* Prism's Rust bindings prove unworkable for repeated whole-repo parsing
(allocation churn, FFI overhead), or Phase 0 shows Ruby-fidelity differences don't
actually affect precision on the corpus.

## D2 — Pattern syntax: Ruby source + `$METAVARS`, constraints in `where:`
**Decided.** Shape is copy-pasteable Ruby; anything source syntax can't express goes in a
separate constraint block. Rejected the node-constructor form as more expressive and much
worse to write.

*Reverses if:* the corpus turns up common transformations whose *shape* is inexpressible
as Ruby source — likely candidates are anything about arity, ordering, or absence.

## D3 — Distribution: OSS via the tap
**Decided** (user, this session). Consequences: pattern syntax is a public contract from
v0.1; the semantic layer can't hardcode one repo's conventions; "why not ast-grep?" must
be answered in the README on day one.

## D4 — Two Phase-0 corpora
**Decided.** Private monolith (>1M LOC) for real fidelity and perf; a public repo
(Discourse / Mastodon / GitLab) for reproducible benchmarks. One corpus cannot do both
jobs, and an OSS tool challenging an incumbent needs numbers a skeptic can rerun.

## D5 — Phase 1 ships a cache, not an index
**Decided.** Memoize parses keyed by file content hash. Same benefit as an index for the
repeated-invocation case, a fraction of the work, no coherence design problem.

*Reverses if:* Phase 0 shows cold parallel parse over 1M+ LOC is too slow to hide behind a
cache for realistic agent workloads.

## D6 — Symbol index pulled forward to Phase 2
**Decided.** Was Phase 4 in the original plan. At >1M LOC, bare `foo(...)` matching has a
false-positive rate high enough that the refusal contract fires constantly and trains
users to ignore it. Receiver-narrowing makes basic matching usable; it is not a later
enhancement.

## D7 — Two-part safety contract, known-unknowns first-class
**Decided.** "83/83 changed" is unachievable in Ruby and claiming it is a lie. Every
`find`/`rewrite` reports both completeness over static syntax *and* the dynamic-dispatch
sites that could reach the same name. See Q1 — tractability is the open risk.

## D8 — Original Phases 5–7 demoted to vision
**Decided.** A seven-phase plan reads as a seven-phase commitment. Three committed phases;
agent protocol, verification pipeline, breadcrumbs, and Rails intelligence move to
DESIGN.md §9 explicitly labeled uncommitted.

## D9 — No `rwr format`
**Decided.** Contradicted the plan's own separation of rewriting from formatting. Shell
out to an existing formatter.

## D10 — Name `rwr`
Crate name confirmed unclaimed on crates.io (2026-08-20). Consistent with `rq`, `pe`, `gqls`.

## D11 — rwr and rq stay separate; integrate at the interface, not the code
**Decided.** rq (the author's tree-sitter symbol-navigation CLI) has real surface overlap
with rwr's Phase 2 symbol index, but `rq/src/core/symbol.rs` states the decisive fact:
its model covers *"definitions only: call graphs, references, and inheritance are explicit
non-goals."* Everything rwr Phase 2 needs — references, call relationships, inheritance,
receiver resolution — is on rq's non-goals list. Its `Kind` vocabulary is also deliberately
language-agnostic (no `Constant` variant), everything but `cli` is `pub(crate)`, and it's
tree-sitter where rwr is Prism.

rwr builds its own Ruby symbol layer from the Prism parse it is already performing. That
duplicates roughly 400 lines of rq's `lang/ruby` extraction, which is cheaper than a
cross-parser dependency and much cheaper than generalizing rq's model to carry Ruby
specifics it was designed not to carry.

**Integration happens at the interface:** rwr emits the same JSON code-location shape and
exit-code conventions as rq and gqls, so an agent can orient with rq and act with rwr.
Composable Unix primitives (principle 8), not a shared crate.

*Reverses if:* rq's roadmap adds references/call-graph as a first-class goal, at which point
the overlap becomes real rather than superficial.

## D12 — Reimplement the matcher; no ast-grep dependency
**Decided.** ast-grep is tree-sitter-based, so consuming it for matching reintroduces the
exact fidelity problem D1 was decided to avoid, and adds a permanent mapping layer between
two node vocabularies.

The matcher is small: parse the pattern with Prism, walk pattern and target in lockstep,
metavariable nodes act as wildcards, bind captures into an environment. A recursive tree
comparison. The hard parts are the *semantic* decisions (Q4: sequence metavariables,
repeated-metavariable equality, whether captures bind keyword args / blocks / splats),
which must be made either way — ast-grep would save the tree-walk and none of the decisions.

**Scope discipline: implement the matcher, not ast-grep's rule algebra.** Pattern plus a
flat `where:` block first. Relational rules (`inside`, `has`, `follows`, `all`/`any`/`not`)
only if the Phase 0 corpus demonstrates they are needed.

ast-grep remains a Phase 0 measured baseline (D4), not a dependency.

*Superseded:* an earlier suggestion to use ast-grep as an over-approximate candidate
generator with Prism verifying. Rejected on inspection — it requires parsing the repo twice
with two parsers plus a range-mapping layer, and the speed win is illusory because Prism
parse is already fast.

## D13 — Rewriter is a port of TreeRewriter's action tree
**Decided.** `Parser::Source::TreeRewriter` maintains a tree of pending actions with three
invariants: children strictly contained by parent, siblings disjoint and ordered, only
non-replacing actions may have children. Order-independence follows *by construction*, and
partial overlap produces a clean clobbering error rather than corrupt output.

GritQL converged on the same invariant independently — good evidence it is the right shape
rather than an accident of RuboCop's history.

Adopt its three named policies for ambiguous cases (`:accept | :warn | :raise`):
`crossing_deletions`, `different_replacements`, `swallowed_insertions`.

## D14 — `effective_range()` is the only splice-able range; raw `.location` is never exposed
**Decided.** Resolves Q5. A node's effective range is the transitive closure over its
descendants unioning each heredoc's `closing_loc`, computed at splice time; insertion points
are phrased relative to it too.

Prism's `StringNode#location` for a heredoc is only `opening_loc` — the trap is in the
default. `whitequark/parser` needed a hardcoded `Map::Heredoc` for the same reason.

**The enforcement is the decision, not the rule.** RuboCop has had this data for a decade
and still ships heredoc-corruption bugs (#10895, #10320, #6653, #11621). So the capture API
does not expose raw `.location` at all. Unsafe operation unrepresentable, not documented.

**Amended (D111).** "Unioning each heredoc's `closing_loc`" was one byte too generous, and
"the only splice-able range" was one claim too many. `closing_loc` covers `EOS\n`, and that
newline ends the line the *edit* leaves behind, so the union must stop short of it; and a
range built by union cannot answer "what surrounds this subtree", because two nodes sharing
a heredoc share an end. D111 has both, and the reduction that found them.

## D15 — Overlap: find is reentrant, rewrite is outermost-only, partial overlap aborts
**Decided.** Resolves Q3. Conflict unit is the **edit** range, not the match range — minimal
edits mean nested matches usually produce disjoint edits and both apply cleanly.

ast-grep's `Visitor { reentrant: bool }` × pre/post-order is the clean orthogonal model
(its `replace_all` hardcodes `.reentrant(false)` with a TODO conceding bounded reentrancy is
unsupported). rwr: `find` reentrant with nesting metadata, `rewrite` outermost-only, abort on
partial overlap, no auto-fixpoint inside one invocation.

Comby (`Rewrite.substitute_matches`, no guard) and Semgrep (#3577, #3388, #4428) both
silently emit **unparseable output** on overlapping edits at **exit 0**. Aborting instead is
rwr's cheapest credible correctness claim — build the demonstration in Phase 0.

## D16 — Metavariable semantics: occurrence counts + AST equality
**Decided.** Resolves Q4. Adopt IntelliJ SSR's **min/max occurrence counts**, which unify
single, optional, sequence, and must-not-appear under one mechanism instead of four sigils.

Repeated metavariables require **AST equality** (Semgrep's choice), not textual equality
(Comby's `==`, a known mistake rwr can simply avoid).

Deferred but noted: GritQL's `bubble` frames repeated-metavar equality and multiple-matches
as the same knob; Coccinelle's `position` and `fresh identifier` metavariable kinds are both
directly useful later.

## D17 — CLI, JSON, and exit-code contract inherited from rq
**Decided.** Specified in `docs/cli-conventions.md`. Public contract from v0.1, same status
as D2. Key points: `-j/--json` and `-J/--ndjson` on every command that prints; stable field
names; scoping via repeatable `-p/--path` plus rg-style positional dirs; gitignore and
vendored/generated exclusion by default; progress UI suppressed when not a TTY.

Exit codes distinguish **retryable** (2 — matches skipped inside a rewritten range, rerun
makes progress) from **terminal** (3 — ambiguity needs judgment). Collapsing them makes an
agent either abandon recoverable work or spin on unrecoverable work. Never Comby's
always-0.

---

# Amendments

## D1 amended (rationale corrected, conclusion unchanged)
The original rationale leaned on "tree-sitter's error recovery silently guesses." That is
**overweighted** — tree-sitter marks ERROR/MISSING nodes explicitly, so a refuse-on-error
policy neutralizes malformed input entirely.

The decisive argument is **silently different-shaped trees for valid Ruby**, which are
undetectable because nothing is marked. Confirmed concretely by the prior-art survey:
Semgrep's Ruby grammar excludes heredoc bodies from the CST entirely (#2258); Comby
truncates `def…end` when a heredoc body contains `end`.

Stronger still, and connecting D1 to the product thesis: **a tree-sitter-based tool
structurally cannot report its own parse blind spots, because its parser never admits to
having any.** D1 and the residue-reporting differentiator are the same argument at different
levels.

Reversal cost corrected: rewriting the matcher against a new node vocabulary — weeks, not
days. The earlier implication that parser-agnostic structure makes this cheap was wrong.

## D5 amended — cut the cache entirely, pending measurement
Original framing (cache vs index) was the wrong comparison; the real one is
**cache vs nothing**. Prism is a fast C parser and deserialization plus hash invalidation may
not beat reparsing. Phase 1 ships no persistence at all. Revisit only if Phase 0
measurement (d) shows cold parallel parse is too slow.

*Counter-argument on record:* rq's `--wait DUR` / `--no-wait` pattern makes a warming index
safe for agents rather than merely tolerable (answer from what is committed, report a
retryable status, never hang). If persistence returns, it returns with that pattern.

## D7 amended — known-unknowns narrowed to name-scoped residue reporting
The original formulation ("which dynamic-dispatch sites may reach this name") is a dataflow
problem and will not be low-noise at 1M LOC. The proposed fallback — a repo-wide aggregate
of fully-dynamic sites — is worse than noise: constant per repo, identical for every query,
zero information about the rewrite at hand.

Replaced by **name-scoped residue reporting** (DESIGN.md §4), which is lexical plus AST
context and needs no dataflow. Two consequences: it applies to **name-anchored rules only**
(a rename has a target identifier; `return nil → return` does not), and the truly-dynamic
inventory becomes a separate one-time `rwr audit` if ever wanted.

Novelty re-checked: the *shape* is standard (Semgrep's 17-variant `skip_reason`), the
*content* is not — every existing implementation reports mechanical failures ("could not
process these bytes"), never semantic ones ("this file scanned fine and there is still a
`send(name)` on line 47").

**"Name-anchored" needed a test, and for a while did not have one.** `anchors()` collected
every literal call name anywhere in a pattern, which makes a rule about a *shape* look
name-anchored: `$R.select { |$P| $B }.first` anchored on `select` and `first`, and reported
every `.first` in the repo — 3,752 occurrences on Discourse, burying the account the feature
exists to give. A rule is name-anchored when the pattern **is that name applied to
metavariables**: the root is a call with a literal message, and its receiver, arguments and
block are metavariables or absent. `$R.display_name` and `$R.set_size($A)` qualify;
`$R.select { }.first` does not, because a bare `.first` elsewhere is a different program,
not a site the rule failed to convert. Pinned by
`residue::tests::a_shape_rule_is_not_name_anchored`.

## D18 — Metavariables are substituted before parsing, not parsed as globals
**Decided.** Resolves the largest hole the case studies found (`docs/use-cases.md`
finding 1).

D2 says a pattern is Ruby source parsed by Prism. That makes `$M` a *global variable*
token, which lexes only where a gvar is legal: expression positions. `foo($A, $B)` works;
`$X.$M`, `def $M`, `:$M`, `$K: v`, and `Foo::$C` do not lex at all — killing method-name,
symbol, keyword-name, and constant matching, and with them the whole modernization family.
The product's core bet on Prism strictness caused this.

**Resolution — pre-lex placeholder substitution.** Rewrite each `$NAME` to a syntactically
valid identifier before parsing, recognize the placeholder in the resulting tree, and map
back to the metavariable. Constants require a capitalized placeholder and everything else a
lowercase one; since the required case is not knowable before parsing, parse with the
lowercase form and retry with the constant-cased form on failure. Patterns are tiny, so the
retry is free, and the procedure stays deterministic.

*Reverses if:* a placeholder-collision or round-trip-fidelity problem makes substitution
unreliable, in which case the fallback is a documented contract limit on where
metavariables may appear — which would cost several transformation families.

## D19 — Relational constraints ship in v0.1, not deferred
**Decided.** Amends D12's "implement the matcher, not ast-grep's rule algebra; add relational
rules only if the corpus demands them." The corpus demanded them at entry #1: the first
realistic rename needs `inside: class User` to catch implicit-self call sites.

`inside:` ships in v0.1. The rest of the algebra (`has`, `follows`, `all`/`any`/`not`) stays
deferred under D12's original reasoning.

## D20 — Residue keys are receiver-qualified where a receiver is known
**Decided.** The "identifier too common; N occurrences, not enumerated" degradation in
DESIGN.md §4 collides with Rails naming: `create`, `update`, `call`, and `perform` are
simultaneously the likeliest migration targets and the names the clause abandons. The
differentiator zeroes out exactly where it is needed most.

Where a receiver resolves, residue is keyed on **co-occurrence** — `Payments::Charge` near
`create` — rather than on the bare identifier. This depends on the symbol layer, so full
benefit lands in Phase 2; Phase 1 degrades to bare-name residue and says so.

**Consequence for Phase 0 measurement (a):** the spike must include at least one *common*
Rails-shaped name, not only a distinctive one like `calculate_payroll_tax`. Testing only
distinctive names measures the easy case and passes for the wrong reason.

## D21 — Preview by default; `--write` is the only thing that touches disk
**Decided.** Reverses `cli-conventions.md`'s original `--dry-run` framing, which implied
write-by-default.

Every peer defaults to preview and requires an explicit flag to mutate: ast-grep
(`-U/--update-all`), semgrep (`--autofix`), ruff (`--fix`), biome (`--write`), rubocop
(`-a`/`-A`).

The argument is asymmetry: **a forgotten `--dry-run` is unrecoverable; a forgotten `--write`
is recoverable** — the agent sees no files changed, reads the diff, retries. It also deletes
a flag, since preview-as-default makes `--dry-run` unnecessary.

Naming follows biome, which renamed `--apply` to `--write` in v1.8 for consistency and
discoverability. Explicitly *not* rubocop's `-a`/`-A`, which differ only by case — trivially
mistyped by a model composing a shell string, and indistinguishable in a log.

## D22 — `rwr check`: an enforcement verb with inverted polarity
**Decided.** Two independent investigations converged on needing it — the case studies
(`docs/use-cases.md` finding 8) and the UX research (`docs/ux-research.md` §3.2).

In search mode "no match" is a negative result. In enforcement mode "no match" *is* success.
pre-commit's contract is "the hook must exit nonzero on failure," so a verb with search
polarity would block every commit where a rule correctly matches nothing — the common case.
The same exit code cannot mean both, so the verb carries the polarity.

Precedent: ast-grep's `run` exits 0 on a match (grep semantics) while `scan` exits 1 on a
rule match (lint semantics) — one binary, opposite conventions, chosen per subcommand.

`check` never writes. Mutation stays on `rewrite --write` (D21) rather than a fourth verb.

## D23 — Output is a tagged event stream, not an array of matches
**Decided.** `cli-conventions.md` originally specified `--json` as a pretty array. A
homogeneous array cannot carry heterogeneous records — matches, skipped files, residue
occurrences, conflicts, and a summary.

`--ndjson` follows cargo's `--message-format json`: one object per line with a
discriminator (`match`, `edit`, `skip`, `residue`, `conflict`, `error`, `finished`).
`--json` follows semgrep's multi-array object.

**The `finished` terminator is load-bearing**, not decoration: an agent reading a truncated
stream cannot otherwise tell "done" from "died halfway." ripgrep ships the equivalent as its
`summary` message.

---

## D17 amended — exit-code layout corrected
Three errors in the original layout, all found by `docs/ux-research.md` §3.2:

1. **`2 = retryable` collided with a near-universal `2 = error`** (grep, ripgrep, ruff,
   rubocop, biome, jq, semgrep). D11 wants an agent that learned rq to transfer, and this was
   the one number guaranteed to mislead it. Error is now 2; retryable moved to 4, refused to 5.
2. **A single polarity could not serve both search and enforcement** — see D22.
3. **Pattern-parse errors were not distinguished from source-parse errors.** They demand
   different responses (fix the rule vs skip the file) and now get their own code, 3,
   following jq's compile-vs-runtime split.

Also settled: **error does not win over match.** ripgrep returns 2 if anything errored even
when it matched; rwr returns 0 with the skip recorded in the JSON, consistent with DESIGN.md
§4's "reported and skipped." This differs from rg and is therefore documented explicitly.

## D24 - MCP: five tools on the read/write boundary, writes gated by a plan id
**Decided** (design; ships post-Phase-2). `rwr_find`, `rwr_check`, `rwr_plan`, `rwr_apply`,
`rwr_info` - never one fat tool with a mode flag, because MCP annotations are per-tool and a
write mode permanently taints the read path.

**`rwr_apply` accepts only a `plan_id` that `rwr_plan` mints.** Preview stops being a
forgettable flag and becomes the only path to a write - principle 5 (make unsafe operations
unrepresentable) applied to the API rather than only the capture surface.

Context: this MCP space is empty rather than merely under-served - no servers for comby,
jscodeshift or OpenRewrite, and ast-grep's is dormant, returning 194k-token results against a
25k cap with the maintainer rejecting pagination on principle. But a counter-argument is on
record that a *skill over the CLI* beats an MCP server outright. rwr's MCP therefore earns
its keep through **the transaction**, not through search.

## D25 - Edit preconditions are content-addressed per edit, not per file
**Decided.** Amends DESIGN.md section 7. A per-file content hash over-rejects: any unrelated
line moving anywhere in the file kills the whole transaction, which in a busy 1M-LOC repo
means a large rewrite can never land.

Each edit carries `<path>:<index>@<digest>`, the digest covering that edit's own effective
range. Serena arrived at the same contract independently.

## D26 - No config file in v1; ship `--isolated` anyway
**Decided.** ESLint's flat-config postmortem is the strongest evidence any tool has produced
against hierarchical config, and ruff - which avoided the cascade merge - still accumulated
six issues around hierarchical `exclude`, including `ruff --force-exclude .` reporting "no
Python files" at exit 0.

Rules are files passed explicitly; there is nothing a config file must hold in v1.

Ship `--isolated` regardless, as a no-op that harnesses and hook definitions can pass
forward-compatibly. If config ever arrives, every existing caller is already immune to it.

## D27 - MCP `plan`/`apply` collapse into one `rwr_rewrite`
**Decided.** Reverses the five-tool shape in D24, which was recorded from a research
recommendation without being pressure-tested.

D24's justification - "MCP annotations are per-tool, so a write mode taints the read path" -
is sound, but it supports splitting **read tools from write tools** (`rwr_find`/`rwr_check`
vs `rwr_rewrite`). It does not independently support splitting `plan` from `apply`. The two
splits were conflated.

Three problems with the plan/apply split:
- **It contradicts the CLI.** D21 already made preview the default and `--write` the
  mutation. An MCP with a different shape makes an agent learn the tool twice.
- **It introduces state with no compensating gain** - a `plan_id` needs a home, a lifetime,
  expiry and invalidation. Under D5 (no persistence) the process exits between calls, so the
  id would reference data, not a warm parse. There is not even a performance argument.
- **It manufactures the race D25 exists to fix**: plan at T0, apply at T1, files change in
  between.

**Replacement - stateless optimistic concurrency.** `rwr_rewrite(rule, write: false)` returns
the plan with per-edit digests; `rwr_rewrite(rule, write: true, expect: [digests])` applies
only if they still match. The plan is data the agent holds, not server state. `expect` is
optional, since CI wants a blind apply.

Four tools: `rwr_find`, `rwr_check`, `rwr_rewrite`, `rwr_info`.

## D28 - No undo journal; a clean-tree precondition instead
**Decided.** rwr does not implement revert/undo.

An undo journal is a *recovery* mechanism in a design that has consistently chosen
*prevention*: D14 makes unsafe splicing unrepresentable, D25 uses preconditions rather than
rollback, and apply is already atomic so a half-written state cannot occur. A journal would
also duplicate git badly - retention, staleness, interaction with stash and rebase, and the
"undo after I already committed" confusion.

The real gap it would have filled: `git checkout -- .` also destroys the user's *own*
uncommitted work, so "undo only rwr's changes" is genuinely not expressible in git alone.

**Closed by precondition instead.** rwr refuses to write a file whose worktree content
differs from the git **index**, unless `--allow-dirty` is passed. Then
`git checkout -- <files>` is an exact and complete undo, and rwr prints that command.

**Index, not HEAD** - the distinction is load-bearing. Inside a pre-commit hook (D22) files
are staged by definition, so a HEAD-based precondition would refuse on every autofix run and
force `--allow-dirty` into the common path, tripping this decision's own reversal condition
on day one. `git checkout -- <file>` restores from the index regardless, so index-clean is
simultaneously the weaker precondition and the one that makes the undo exact. For the
`--allow-dirty` case, emit the reverse patch in the JSON so `git apply -R` works.

*Reverses if:* real usage shows `--allow-dirty` is the common case rather than the exception,
which would mean the precondition is not actually closing the gap.

---

## D25 withdrawn - no edit preconditions at all
Per-edit content addressing existed to fix per-file hashing's over-rejection. With the
precondition itself removed (D28 withdrawn, below) there is nothing left to fix.

## D28 withdrawn - no clean-tree precondition, no `--allow-dirty`
Overbuilt. `sed -i`, `rubocop -a`, `ruff --fix` and `prettier --write` all write without
policing git state, and D21's preview-by-default already covers the risk the precondition
was guarding. "Refuses to run because your tree is dirty" is a well-earned annoyance, and the
flag existed only to escape a restriction rwr imposed on itself.

The gap D28 named is real but rare - `git checkout -- .` also discards the user's own
uncommitted work - and the near-free mitigation survives without any of the machinery: the
preview diff **is** the reverse patch, so `git apply -R` works on output rwr already emits.

## D27 amended - `rwr_rewrite(rule, write: bool)`, no `expect`
The optimistic-lock parameter is dropped.

Within a single invocation, read and write are milliseconds apart - there is no race. The gap
exists only between an MCP preview call and a later write call, and the write call recomputes
from current state regardless. So digests were preventing *surprise*, not *damage*: atomic
apply and reparse-verify already prevent corruption.

And the surprise is acceptable, because **the unit of review is the rule, not the edit
list.** If a file changed and the recompute yields 84 edits where the preview showed 83, the
84th is a correct application of an already-approved rule. Recomputing beats replaying a
stale plan.

Residual risk, stated rather than defended against: an apply may differ from its preview.

*Reverses if:* real usage shows agents materially harmed by preview/apply divergence - in
which case the fix is per-edit digests (the withdrawn D25), not a server-side plan.

## D21 amended - `--dry-run` exists, and overrides `--write`
Preview remains the default. `--dry-run` is added back, but *not* as a synonym for the
default - it is an override that beats `--write`.

The case the default cannot serve: a hook definition or CI job has `--write` baked into a
fixed command line, and rehearsing it should not require editing it.

```
rwr rewrite timecop.yml --write              # as shipped
rwr rewrite timecop.yml --write --dry-run    # same line, rehearsed
```

Secondary benefit: `--dry-run` is the flag a user or agent types from habit, and it should do
the expected thing rather than error. Costs one no-op flag.

## D29 - The verb carries the mode: `check` looks, `rewrite` does
**Decided.** Supersedes D21 and its amendment. Both `--write` and `--dry-run` are removed.

D21 chose preview-by-default with `--write`, copied from ruff/biome/rubocop. The amendment
then added `--dry-run` back as a `--write` override. The result was three spellings for two
behaviours - incoherent, and the incoherence was a symptom rather than the disease.

**The disease was the verb name.** Preview-by-default is right for tools whose verb is
already a reporting word (`ruff check`, `biome check`, `rubocop` the linter). Ours says
`rewrite`. A command named `rewrite` that does not rewrite is a mismatch no documentation
fixes, and the design kept growing flags to explain it away.

**Resolution:** mode moves onto the verb, exactly as D22 already moved polarity onto the
verb. `rwr check` = what would happen. `rwr rewrite` = do it. Zero mode flags.

Supporting evidence: dprint's `fmt`/`check` split - the subcommand says whether it mutates -
was ranked *above* biome's `--write` by the UX research, and `cargo fmt` writes by default
because its verb is an action word.

The "forgotten flag is unrecoverable" argument that justified D21 does not survive the
change, because there is no flag to forget. Typing `rewrite` when you meant `check` is a
rarer and more deliberate error than omitting a flag on a command you fully intended to run.

`check` serves both audiences on one polarity: exit 1 means "violations" to CI and "there is
work to do" to a human previewing. Same number, both readings correct.

*Reverses if:* users report accidental writes at a rate that a flag would have prevented -
though note the accident would then be typing the wrong verb, which a flag does not guard.

## D30 - Positional shorthand, read-only by construction
**Decided.** `rwr <pattern> [replacement]` works without a subcommand:

```
rwr 'foo($A, $B)'                          # = rwr find
rwr 'foo($A, $B)' app/models lib/          # scoped to those paths
rwr 'foo($A)' -r 'bar($A)'                 # = rwr check (preview)
rwr rewrite 'foo($A)' -r 'bar($A)' app/    # write - verb still required
rwr rewrite rule.yml app/models            # write, with where: constraints
```

Matches rq's shape (`rq <query>` as the default command), so the tool family stays
learnable as one thing - the interface-level integration D11 chose.

**The load-bearing constraint: the shorthand cannot write.** A two-argument form that
silently mutated a repo would reintroduce write-by-default in its most dangerous shape - no
verb admitting what is happening - undoing D29 through the back door. Terseness must never
buy a foot-gun, so the shorthand desugars only to `find` or `check`, and mutation always
requires typing `rewrite`. Pinned by
`tests/cli_e2e.rs::shorthand_with_replacement_cannot_reach_rewrite`.

Pattern-plus-replacement sugar is available to `rewrite` too, so the one-liner path to a
write exists - it just says so. This also gives natural progressive disclosure: bare
pattern/replacement for simple cases, a rule file exactly when `where:` is needed.

Agents, MCP and CI use explicit verbs; the shorthand is a human affordance.

*Ambiguity note:* a pattern that is literally a subcommand name (`rwr find`) resolves as the
subcommand. Acceptable - rq has the same collision - and `rwr find 'find'` disambiguates.

## D31 - Trailing positionals are paths; the replacement is `-r`
**Decided.** Every verb takes `[PATH...]` as trailing positionals - files or directories,
rg-style, sugar for repeated `--path`. The replacement template moves to `-r/--replace`.

**Why the replacement cannot stay a positional.** With both, `rwr 'foo($A)' app/models` is
ambiguous: is the second argument a replacement or a path? The only way to decide is to probe
the filesystem, which is a *guess* - and principle 2 is refuse rather than guess. The
ambiguity is removed structurally rather than by convention.

**Why paths win the positional slot.** Scoping a search is far more frequent than a one-liner
rewrite; rg users type paths constantly. `-r` also matches ast-grep, and the tool's own
one-line pitch is "rg/sed for Ruby programs" - so trailing paths are the shape users arrive
expecting.

Files and directories are not distinguished, exactly as in rg. `--path` remains available as
the explicit repeatable form, matching rq.

Pinned by `tests/cli_e2e.rs::trailing_positionals_scope_the_search`, which fails if a path is
ever routed as a replacement.

## D32 - Metavariable surface syntax
**Decided.** Completes D16, which settled the *semantics* (occurrence counts, AST equality)
but left the spelling unwritten - the last piece of D2's v0.1 public contract, and the one
every case study needed.

Two orthogonal axes rather than four forms to memorise: `*` means many, `_` means don't care,
`$NAME` binds.

|            | one node | zero or more |
|------------|----------|--------------|
| anonymous  | `_`      | `*_`         |
| captured   | `$NAME`  | `*$NAME`     |

**All four are valid Ruby**, which is the point. `*` is Ruby's own splat and `_` its own
throwaway, so the audience needs no new concepts, and Ruby's grammar validates position for
free: sequences are legal exactly where splats are - argument lists, arrays, block params,
destructuring - which is exactly where they are wanted. `*_` is already idiomatic Ruby for
"rest, ignored".

Optional, exact counts and must-not-appear are `where:` refinements over D16's occurrence
counts; `$NAME` defaults to `{min: 1, max: 1}` and `*$NAME` to `{min: 0, max: unbounded}`.
Inline covers the common cases, `where:` the precise ones - so the CLI one-liner (D30)
reaches sequences but not must-not-appear, the intended progressive disclosure.

**Collision - Ruby globals are spelled `$foo`.** If every `$X` were a metavariable, `$stdout`
could never be matched literally. Resolved by case: captures are uppercase, so `$stdout`,
`$_`, `$1` and `$:` are literals needing no escape. Only uppercase globals (`$LOAD_PATH`,
`$DEBUG`, `$PROGRAM_NAME`) remain ambiguous and escape as `\$LOAD_PATH` - rare enough in
codemod work to prefer an escape over a worse rule.

**No exceptions.** An earlier draft used `$$$NAME` for sequences and `$_` for anonymity,
which forced a documented carve-out because `$_` is a real Ruby global. Spelling anonymity as
plain `_` removes the carve-out rather than excepting it, and hands `$_` back as a literally
matchable global.

Implemented as a pure lexical scanner in `src/pattern/metavar.rs`, ahead of any parsing,
since D18 substitutes metavariables before Prism sees the pattern. Seven tests pin the rules,
including the global collision, the `_` word-boundary rule, and that a bare `*` is
multiplication.

*Reverses if:* the escape proves load-bearing in practice (i.e. matching uppercase globals is
common), which would argue for an explicit sigil instead of a case rule.

### Superseded draft: `$$$NAME` for ast-grep compatibility

The first version of D32 used ast-grep's `$$$NAME` / `$_`, chosen for switching cost on the
theory that "the patterns you already have, better results" is the adoption story.

Dropped in favour of the 2x2 above, which is smaller (no exceptions), self-documenting to
Ruby programmers, and natively parseable. The migration cost is paid once, in code, by the
deferred `rwr import` - rather than forever, in a syntax every reader must learn.

Note the assumption behind the original choice was never tested: there is no evidence anyone
writes ast-grep Ruby rules at volume. Phase 0 can check cheaply before any importer is built.

### Considered and rejected: a cleaner alias alongside `$$$`

Supporting both `$$$NAME` (ast-grep compatible) and a nicer spelling such as `$..NAME` or
`$*NAME`.

**Rejected on two grounds.**

First, the readability advantage is smaller than it looks, because **every punctuation sigil
collides with a Ruby global**. That namespace is nearly exhausted: `$*` (ARGV), `$$` (pid),
`$.` (line number), `$_`, `$~`, `$&`, `` $` ``, `$'`, `$+`, `$!`, `$@`, `$/`, `$\`, `$,`,
`$;`, `$?`, `$:`, `$"`, `$<`, `$>`, `$0`-`$9`. So `$..` collides with `$.`, and `$*NAME` -
the most Ruby-idiomatic candidate, since `*` is Ruby's own rest operator - collides with
ARGV. Collision was cited against `$$$` when D32 was made; it is in fact not a discriminator,
because there is nowhere clean to stand. That leaves taste versus migration cost, and only
one of those is measurable.

Second, two spellings for one concept is a permanent tax with **no offsetting reduction**. A
canonical form must still be chosen for documentation, `--explain` output and error messages,
so the alias is pure addition - and being a public contract, removing it later would be a
breaking change. Every rule a reader encounters, they must know both spellings.

**The better shape for the same instinct is an importer, not a dialect:** `rwr import
<ast-grep-rule>` converting to canonical rwr syntax once. Strictly stronger as adoption
("we port your rules" beats "we tolerate your syntax") and it costs nothing at read time
forever after - the same pattern as D26's `--isolated`. Deferred to vision until Phase 0
shows whether ast-grep migration demand is real; building it now is speculative.

## D33 - Sequence transforms in rewrite templates: a closed set
**Decided.** Rewrite templates may apply a transform to a *sequence* capture:

```yaml
match:   '[*$ITEMS]'
rewrite: '[*$ITEMS.sort]'
```

**Disambiguation is by arity, not by name.** `$X.sort` on a single capture is legitimate
*literal* output - `foo($X)` -> `$X.sort` is a rewrite someone would want - so `.sort` cannot
blanket-mean "transform". A sequence capture is not a value but a list of nodes spliced into
a position, so `*$ITEMS.sort` has no competing literal reading. It also matches Ruby's own
semantics: `[*a.sort]` splats the sorted thing.

An unrecognised transform name is an **error**, never silent literal output (principle 2).

**The closed set, defined so it cannot erode.** Principle 8 forbids embedded scripting, and
"just add `sort_by`" is exactly how that boundary would go. So the set is not a list of
blessed names but a definition: **zero-argument, deterministic, total, sequence-to-sequence.**
No blocks - a block is user code, which is the line.

That admits `sort`, `uniq`, `reverse` and excludes `sort_by`, `select`, `map` by
construction.

**Ordering:** `sort` compares **effective source text** (D14's range). The only general answer
for arbitrary expressions, and what "alphabetise" means to a human. Applies uniformly to
`%w[]` literals, symbol arrays, and hash pairs (sorting `AssocNode`s by their source).

*Reverses if:* real rules need an ordering source text cannot express - e.g. sorting by symbol
name where elements carry differing quoting - which would call for a small set of named
comparators rather than an expression language.

## D34 - Indentation repair, not formatting
**Decided.** Resolves the tension between principle 7 (rwr does not own style) and the fact
that every rewrite disturbs indentation.

The distinction:

> rwr does not impose style. rwr avoids *breaking* existing style.

**In scope:** re-indenting the regions rwr rewrote, so inserted multi-line text lands at the
correct column. This is not a style feature - without it the "minimal diff" promise is already
broken, because the diff contains whitespace damage rwr itself caused. Repair what was
disturbed, touch nothing else.

**Out of scope:** formatting a file, enforcing a layout style, or anything resembling a
general Ruby formatter. Those shell out - syntax_tree is the natural target, being written by
the Prism author and therefore sharing our parse lineage. `rubocop -a Layout` and standardrb
also work.

**On rubyfmt as a reference** (author asked): little to borrow for the narrow job. Its hard
problems - line-breaking decisions, idempotence, comment placement under reflow - are
full-formatter problems. Indentation repair needs only a target column and leading-whitespace
adjustment. *(Its current maintenance status was not verified; the session's web search budget
was exhausted.)*

The exception is **comment placement**, which is genuinely relevant because sorted arrays
(D33) made comment-attachment-under-movement load-bearing. syntax_tree is likely the better
reference there than rubyfmt.

## D35 - Comment attachment under movement
**Decided** at principle level; details deliberately left to iterate (author, this session).
Unblocks D33's sorted arrays, which made this load-bearing.

**The rule: a comment moves with the element it belongs to, and belonging is by adjacency.**

| Case | Attachment | Behaviour |
|---|---|---|
| **Trailing** - same line, after an element | that element | moves with it |
| **Leading** - own line(s) directly above an element, no blank line between | that element | moves with it |
| **Interior** - inside a multiline element | that element | moves automatically (already inside its `effective_range`, D14) |
| **Dangling** - after the last element, or separated by a blank line | the container | stays put |
| **Ambiguous** - shares a line with more than one element | none | **refuse** (exit 3) when the transform reorders |

Interior and dangling need no machinery - the first falls out of `effective_range`, the second
out of not attaching.

**Why ambiguous refuses rather than guessing.** A comment on a multi-element line has no
unambiguous owner, and silently reattaching it to a neighbour is exactly the quiet wrongness
the design exists to prevent (principle 2). The case is narrow - it fires only on a
multi-element line *with* a comment *during a reordering transform* - and the escape is
obvious: put one element per line and rerun. `--explain` names the comment and the line.

**Deliberately not settled yet**, to be driven by real rules rather than speculation:
- Blank-line handling around moved leading comments.
- Whether a leading comment block separated from its element by other trailing comments
  attaches, and to what.
- Magic comments and `# rubocop:disable` directives, which have semantics beyond position and
  probably should never move.
- Whether refusal is too strict in practice, or should degrade to a warning with the comment
  left in place.

## D34 confirmed - indentation repair is in scope
Author confirmed (this session) that both comment handling and indentation repair should ship,
on the reasoning in D34: without them the minimal-diff promise is broken by damage rwr itself
caused. Details may iterate; the commitment does not.

## D20 amended - residue degradation keys on receiver-shape diversity, not frequency
Phase 0 measurement (b) corrects the premise. D20 assumed the "identifier too common; N
occurrences, not enumerated" fallback would fire on the commonest Rails names, and that this
was where the differentiator would be weakest.

Measured on rails (309,683 call sites), commonness and tractability turn out to be
**different axes**:

| name | sites | constant receiver | tractable? |
|---|---:|---:|---|
| `create` | 875 | **75%** | yes - mostly `Foo.create`, statically known |
| `name` | 2,067 | 2% | no - six receiver shapes, nothing pinned |
| `id` | 1,608 | 0% | no |
| `value` | 335 | 0% | no |

`create` is among the commonest names *and* among the most tractable, because three quarters
of its call sites name their receiver outright. Keying the degradation on raw frequency would
abandon it needlessly.

**Amended rule:** degrade to "not enumerated" based on **receiver-shape diversity** at the
call sites - how much of the name's usage the index can actually pin - rather than on how
often the name appears. A name used 2,000 times with a known receiver is fine; a name used 300
times across six unresolvable shapes is not.

This also sharpens the Phase 0 (a) residue spike: it should pick targets by *shape diversity*,
not by picking one rare and one common name.

## D36 - The comparator is generated from Prism's schema; locations never compare
**Decided** after an independent staff-engineer review rejected the first proposal.

**What was rejected.** "Two nodes are equal iff same variant, same children, and equal
*interstitial source* (bytes not covered by a child, whitespace-normalised)." It promised zero
per-node-type code and free concrete-syntax sensitivity. It was wrong twice over:

- **It contradicts decisions already recorded.** DESIGN.md section 2 says `and`/`&&` and
  rocket-vs-shorthand are distinguishable *by a `where:` predicate* - core equality is
  tree-equality and spelling is opt-in. Interstitial equality inverts that, making spelling
  mandatory with no way to opt out. It also reintroduces exactly the textual comparison D16
  rejected as "Comby's known mistake", at the heart of node equality: `1_000` != `1000`,
  `"x"` != `'x'`, `foo a` != `foo(a)`.
- **Two decisive failures.** Trailing commas: `foo(a, b,)` vs `foo(a, b)` differ only in
  interstitial text that whitespace normalisation does not touch, so every multiline literal
  silently fails to match - and trailing commas are on the author's wanted-rules list.
  Heredocs are worse and in the worse direction: per D14 a heredoc node's range is
  `opening_loc` only, so interstitial comparison never sees the bodies and two calls with
  *different* heredoc content compare **equal**. A silent false match is the worst outcome the
  design admits.

**What replaces it.** Two nodes are equal iff **same variant, equal atoms, and pairwise-equal
children** - where an atom is a name, value, or semantic flag. **Locations never participate.**

`ruby-prism` vendors `config.json`, the machine-readable schema Prism's own `build.rs`
consumes. Field census across all 151 nodes: 190 child fields, **228 location fields**, 67
`constant` fields (where `CallNode.name` hides - the trap that started this), 18 value fields,
15 flag families. Only 66 of 151 node types carry atoms at all.

**So the comparator is generated from that schema, not hand-written**, and drift is defined out
of existence twice:
- A new Prism *variant* fails a non-exhaustive match -> **compile error**.
- A new *field* on an existing variant - the genuinely silent case - fails a **parity test**
  that reads the vendored `config.json` and asserts every field of every node is classified as
  child, atom, or ignored-location. Refuse-rather-than-guess, applied at the meta level.

**Atom policy** (the part deserving judgement - a table, not a codebase):

| field kind | rule |
|---|---|
| `constant*` | compare **resolved bytes**, never ids - pattern and target come from different parses with different constant pools |
| `string` | compare **unescaped values**, so `"x"` == `'x'` and **heredoc bodies compare correctly with zero heredoc-specific code** - the case that killed interstitial becomes free |
| `integer` / `double` | value compare: `1_000` == `1000`, `0x10` == `16` (base is spelling) |
| flags | per-family semantic mask: ignore parse artifacts (`VARIABLE_CALL`, so `foo` == `foo()`), compare semantic bits (regex `i`/`m`/`x`) |
| `location*` | never compared. `AndNode::operator_loc` and friends stay `where:` predicates, as section 2 promised |

**One comparator, three consumers**, for conceptual integrity: matching, D16's repeated-metavariable
`ast_eq`, and section 7's reparse-verify. If each grows its own equality they drift, and the
verify step stops guarding the matcher. The equality semantics are a **public contract** and
belong documented in one place.

Performance falls out: discriminant plus root atom rejects nearly every candidate in O(1), so
matching is O(target nodes).

## D18 amended - repair is per-placeholder, not per-pattern
D18 proposed parsing with lowercase placeholders and retrying capitalised. That cannot serve a
pattern needing both: `class $C; [1].each { |$P| $P }; end` requires an uppercase class name and
rejects an uppercase block parameter.

So the retry is per-placeholder: on a parse error, flip the case of the placeholder nearest the
error offset and try again, bounded by the placeholder count. Patterns are tiny, the loop is
cheap, and it stays deterministic. Implemented in `src/pattern/prepare.rs`.

**A hazard repair cannot see.** `Foo::bar` is a method call and `Foo::Bar` is a constant, so
`Foo::$C` parses under *either* casing and the placeholder's case silently decides what the
pattern means. There is no parse error to react to. The matcher must therefore treat a
placeholder as a wildcard by name rather than trusting the node type it landed on - pinned by
`scope_resolution_parses_under_either_casing`.

**A failed repair reports the attempt that got furthest**, the first on a tie, as D129's wrapper
does. A flip that fails sooner is a casing artefact: `def fetch($A)` fails for want of a body, and
reporting the last attempt told the author `$A` was a constant parameter. A `def` pattern that
parses once `= _` is appended also says so, since a bodiless `def` is the natural way to write a
signature and Ruby has no such thing.

## D37 - Comparator implementation: visitor for children, explicit arms for atoms
**Decided.** Implements D36, deviating from its "generate everything from config.json"
recommendation for a reason found while building.

**The constraint.** `ruby-prism` exposes no typed-node -> `Node` conversion: no `as_node()`,
no `From<CallNode> for Node`. Typed accessors return *typed* values - `CallNode::arguments()`
gives `Option<ArgumentsNode>`, not `Option<Node>`. Generating a generic child walk would
therefore mean reconstructing `Node` enum variants from raw pointers per type, which is fiddly
and fragile in a way the codegen was supposed to avoid. D36's recommendation assumed that
conversion existed.

**So the two halves are built differently:**

- **Children: the `Visit` trait's depth-tracked enter/leave hooks.** These yield `Node`
  uniformly, so no conversion problem arises and no codegen is needed. D36 proposed dropping
  this in favour of generated code; the missing conversion reverses that call.
- **Atoms: explicit per-variant arms**, since extracting `ConstantId::as_slice()`,
  `unescaped()`, `value()` requires the typed accessor either way. Only 66 of 151 node types
  carry atoms.

**How the drift risk of hand-written arms is contained** - this is the part that matters, and
it keeps D36's guarantee without its mechanism:

1. The schema parity test (already built) catches a new *field type*.
2. A second parity test asserts every node type that config.json says carries atoms either has
   an arm **or** appears on an explicit `UNIMPLEMENTED` list. A new atom-carrying node cannot
   be silently skipped.
3. **The matcher refuses on an unimplemented atom-carrying node** rather than comparing
   incompletely. This is the right behaviour independent of implementation strategy: comparing
   a node while ignoring atoms it carries is precisely the `foo(a)` == `bar(a)` bug that
   started D36, and refusing is the design's answer to not knowing (principle 2).

That third point converts hand-written arms from a correctness risk into a *coverage* one:
incomplete arms make rwr decline work, never do it wrongly. Coverage can then grow with the
corpus rather than needing to be complete on day one.

*Reverses if:* a future `ruby-prism` adds a typed-node -> `Node` conversion, at which point
full codegen becomes as clean as D36 assumed and should be adopted.

## D49 - Class and instance methods are different methods
**Decided**, after the author asked whether rwr distinguishes `Account#display_name` from
`Account.display_name`. It did not, and that was a correctness bug: `type: Account` rewrote
both, so renaming an instance method silently renamed the unrelated class method too - the
silent wrong edit the whole design exists to prevent.

Receiver resolution yields `Instance(C)` or `Class(C)` rather than a bare name:

| receiver | resolves to |
|---|---|
| `Account` (a constant) | `Class(Account)` - a constant names the class *object* |
| `Account.new` assigned to a local | `Instance(Account)` |
| `self` in an ordinary method body | `Instance(enclosing)` |
| `self` in `def self.x` or `class << self` | `Class(enclosing)` |

Constraints take `kind: instance | class`, defaulting to **instance** - it matches Ruby's own
`Account#foo` notation and is the commoner case.

## D50 - Renames are written in Ruby's method notation
**Decided.** `method: Account#display_name` / `rename: full_name` expands to the rule set a
complete rename needs, rather than making the author write three rules by hand:

1. the definition - `def display_name` (or `def self.display_name` for the dot form), scoped
   `inside:` the class;
2. explicit-receiver calls - `$R.display_name` narrowed by class *and* kind, which also covers
   `self.display_name` since that resolves as an instance receiver;
3. implicit-self calls - a bare `display_name` scoped `inside:` the class, reaching the
   largest receiver bucket (43.5% of rails calls).

The notation is not incidental sugar: `#` versus `.` *is* the instance-versus-class
distinction D49 exists to respect, so the spelling a Ruby developer already uses carries
exactly the information the rename needs. The dot form emits two rules rather than three -
implicit self inside a class-method body is not yet reachable, since `inside:` does not track
singleton context.

## D51 - Inheritance is not modelled; residue is the safety net until it is
**Decided** (roadmap), after the author asked whether rwr handles inheritance and whether
`self` should be distinguished from the lexical class. It does not, and the honest answer has
two halves.

**`self` is an approximation.** Inside `class Account`, `self` is an instance of Account *or
any descendant*. rwr resolves it to `Instance(Account)`, which is right for finding Account's
own definition and its self-calls, and wrong in the strict sense that a subclass override
could be what actually dispatches. For a rename the approximation is usually harmless, because
a rename covers the hierarchy - but it is an approximation and should be named as one.

**Inheritance is unmodelled, and it cuts both ways:**

- *False negatives.* `premium.display_name`, where `Premium < Account`, does not match
  `type: Account`, so a rename misses it - and the method it called has just been renamed away.
  Demonstrated: rwr renamed the definition and the self-call, left the subclass call site, and
  the file no longer ran.
- *Override protection.* If `Premium` overrides `display_name`, renaming `Account`'s must not
  touch `Premium`'s. rwr gets this accidentally right today by matching neither.

**Why this is shipped rather than blocking:** wiring residue into `check` and `rewrite` turns
the gap from *silently broken code* into *reported*. The same run now says:

```
rewrote 2 site(s)
1 occurrence(s) this rule could not account for (0 symbol, 0 string, 1 call, 0 definition):
  inherit.rb:15:1: Call: premium.display_name
```

That is the design working as intended - do what can be proven, refuse the rest, and account
for it - rather than a gap papered over.

**Resolved by D52.** The class-hierarchy index is built.

## D52 - Class hierarchy, built per run
**Decided.** Implements the roadmap item D51 recorded, and closes the gap that produced
demonstrably broken code: renaming `Account#display_name` left `premium.display_name` behind
and shipped a `NoMethodError`.

`src/hierarchy` walks every Ruby file collecting `class X < Y`, giving `descends_from` and
`descendants_of`. Two constraints consume it:

- `where: { $R: { type: Account, subclasses: true } }` admits receivers whose class descends
  from Account, reaching subclass call sites.
- `scope: { inside: Account, subclasses: true }` admits descendant classes, reaching an
  **override's definition** as well as the original's.

**Both halves are needed together.** Reaching subclass call sites without renaming an
override's definition breaks the code, and renaming the definition without the call sites
breaks it the other way. The method notation (D50) therefore sets both, because that is what a
rename means.

**Off by default.** Narrowing may only ever narrow (D49's principle), so a bare `type:`
constraint stays exact. A rename opts in; an ad-hoc query does not.

**Built per run, not cached.** Phase 0 measurement (d) found a full rails parse takes under
200ms, so there is no staleness to manage and D5 still holds -- the index that Phase 1
deliberately avoided turns out to be affordable precisely because parsing is cheap. It is
built only when a rule actually asks for subclasses, so an ad-hoc query pays nothing.

A superclass named through a path (`class Premium < Billing::Account`) resolves by its final
name, matching what a `type:` constraint names. Cycles -- impossible in valid Ruby, possible
in a half-written file the walk reads -- terminate rather than hang.

## D53 - Trailing commas belong to the formatter, not to rwr
**Decided**, and by evidence rather than by taste.

A trailing comma is **invisible to rwr's equality**: `[a, b]` and `[a, b,]` compare equal, as
do `foo(a, b)` / `foo(a, b,)` and `{a: 1}` / `{a: 1,}`. Pinned by
`compare::tests::a_trailing_comma_is_not_structure`.

By the tool's own definition of a program, adding one changes nothing. That places it in the
same class as indentation -- presentation rather than structure -- and therefore with the
formatter (principle 7, D34: rwr does not impose style, only avoids breaking it).

**This corrects `docs/rule-corpus.md`**, which listed trailing commas as reachable pending an
inter-node-source predicate. The predicate would have worked -- the comma is findable in the
gap between the last element and the closing delimiter -- but building it would have made rwr
a formatter through the back door.

**The line is where it should be.** Sorting an array *is* structural, since the element order
differs in the tree. Hash shorthand *is* structural, since `{foo:}` carries an implicit value
node that `{foo: foo}` does not. Trailing commas and indentation are not. rwr does the first
two and shells out for the last two, and the test above is what tells them apart rather than
an opinion.

*Reverses if:* rwr ever grows a concrete-syntax layer for its own reasons, at which point
this becomes nearly free -- but it should not be the reason for growing one.

## D54 - A rule pack is a directory, and every rule carries an id
**Decided.**

`rwr check rules` loads every `.yml`/`.yaml` under a directory, recursively, in path order. A
rule's id defaults to its path within the pack, so `rules/performance/detect.yml` reports as
`performance/detect`, and an explicit `id:` key overrides that.

Three things follow from the directory being the unit, and each was a choice:

**A subset is a subdirectory.** `rwr check rules/performance` is how a family gets turned on.
No config file listing enabled rules, no `--only` flag — the filesystem already expresses
selection, and a second mechanism for it would drift from the first.

**A malformed rule fails the pack.** Skipping it would leave a run that looks complete and is
not, which is the same failure as silently dropping an edit (principle 2). The error names
the file.

**The file is the unit of identity, not the rule.** A `method:` rename expands to three or
four rules, but it is one thing a user turned on and reports as one. Only a rule that names
itself gets its own id.

**Attribution is the point, not decoration.** Before this, a run over a pack could say "27
sites changed" and nothing more. That is not a reviewable answer, and it is the failure mode
of every linter that reports a total instead of a cop name.

*Reverses if:* rules ever need ordering that path order cannot express — a dependency between
rules, say — at which point a manifest becomes necessary and the directory becomes just its
default.

## D55 - Output counts sites, not edits
**Decided**, and it corrects output that shipped in 0.1.0.

A rewrite that changes shape is split by the structural diff into several edits — `select { }
.first` → `detect { }` is two, because the receiver and the block are carried across
unchanged and only the two ends differ. Reporting `edits.len()` therefore said "2 site(s)"
for one place a reader sees in the diff.

`plan` now tags each edit with the match that produced it and counts distinct surviving
matches. A site counts once however many edits it takes, and only if at least one survived
conflict resolution. The JSON field is renamed `edits` → `sites` to match, which is a
breaking change to output that was wrong.

The general form of the mistake: an internal quantity that is easy to reach is not the
quantity the reader is asking about. Edits are an implementation detail of minimal diffs;
sites are what a human reviews.

*Reverses if:* nothing plausible. Edit counts remain available internally where the
conflict-resolution logic needs them.

## D56 - The structural diff aligns across sequence placeholders, and localizes per child
**Decided**, by a bug found in the field rather than in a test.

Two gaps in `structural_diff` made it give up far more often than it needed to, and giving
up means whole-node replacement -- correct, but it re-imposes the template's layout on
everything it covers.

**Sequence placeholders were not aligned.** A pattern child list containing `*$REST` or
`**$REST` is not the same length as the target's, so the diff bailed on length alone. Every
rule using a sequence placeholder therefore lost minimal diffs. `align()` now walks the two
lists together, consuming as many target children as the environment says each sequence
captured, and requiring the same sequence at the same position in the template.

**A diverging child aborted the whole node.** The recursion propagated `None` upward, so one
changed leaf re-rendered its entire ancestor. A child that cannot be diffed is now replaced
*in place*: its template counterpart is restored from placeholder spelling back to `$NAME`,
rendered against the environment, and spliced over that child's `effective_range`. Siblings
keep their bytes.

**Why this mattered more than it looks.** Hash shorthand is the highest-volume rule in the
shipped pack -- 1,759 sites on Discourse -- and it is spelled with double-splat sequence
placeholders. Before this, every multiline hash came back on one line with its trailing comma
gone. rwr was breaking principle 6 and D53's own line about not owning style, on the rule
most likely to be run. The corpus fixture had encoded that output as *expected*, which is the
part worth remembering: a test written after the behaviour confirms the behaviour.

**One trap.** `ImplicitNode` -- the value half of `{foo:}` -- borrows the *key's* location
rather than having one of its own, so a zero-width check does not catch it and localizing
onto it writes the key over the value. It is excluded by node kind, and the parent handles
the assoc whole.

*Reverses if:* nothing plausible. The escape hatch is unchanged -- anything that still fails
to align falls back to whole-node replacement, and `verify` reparses either way.

## D57 - No per-rule options; `unsafe:` carries the caveat instead
**Decided**, and it is the deliberate divergence from RuboCop's configuration model.

RuboCop configures a cop because a cop is Ruby code the user cannot edit: `EnforcedStyle`,
`AllowedMethods`, `Max` all exist to parameterise something opaque. An rwr rule is four lines
of YAML. The rule **is** the option -- there is no direction to configure because the rule
encodes one outright, and the way to get the other direction is to copy the file and swap
`match` with `rewrite`. Adding an options layer would mean a schema, defaults, and a merge
order per rule: reimplementing `.rubocop.yml` to configure something already declarative.

What genuinely cannot live in the rule body is **whether the rewrite can change behaviour**,
because that is a property of Ruby rather than of the pattern. `inject(:+)` returns nil for
an empty collection where `sum` returns 0. `select` on an `ActiveRecord::Relation` names
columns rather than filtering rows. `tr` gives `^` and `\` special meaning that `gsub` does
not. Each is a real input that breaks a rule that matched correctly.

So a rule carries `unsafe: <reason>`. **Presence means unsafe and the value is the reason** --
there is no boolean to set without saying what for, which is the design's whole point.
Unsafe rules are held back unless `--unsafe` is passed, and three things follow:

- **The holding back is reported.** A rule that was not run produces the same zero as a rule
  that found nothing, and those must not look alike -- the same failure as `performance/count`
  matching only `.size` and reading as a clean codebase.
- **The reason prints when the rule fires**, next to the diff. RuboCop has this information
  as `SafeAutoCorrect: false`, in a config file nobody reads at the moment of the edit.
- **Selection stays the filesystem.** A family is a directory, so turning a subset on needs no
  second mechanism.

**This is where receiver narrowing pays.** Half the caveats above are "unless the receiver is
an ActiveRecord relation", which a `where: { $R: { type: Array } }` answers outright. The
unsafe marker is the honest default *until* the rule is narrowed, not a permanent property.

*Reverses if:* a rule ever needs a genuinely numeric or list-valued parameter that cannot be
spelled as a distinct rule -- a `Max:` threshold, say. Nothing in the corpus wants one.

## D58 - Two literal predicates: `is:` and `length:`
**Decided.** Both were forced by rules someone wanted, and each unblocks more than its
requester.

`is: constant|symbol|string|integer|array|hash` constrains a capture's node kind. `length: N`
constrains a string or symbol literal's content in *characters*. Together they are what makes
`gsub` -> `tr` safe rather than plausible: `tr` maps character by character, so the rewrite is
valid only for one-character string literals, and `is: string` additionally keeps an
interpolated `"#{x}"` out, since interpolation is a different node.

**`is: constant` also seeds the substitution, and had to.** The case-repair loop in D18 flips
a placeholder only when the parse *fails*, which cannot help where both casings parse and
mean different things: `rwr_mv_1 = [1]` is a local-variable write and `RwrMv1 = [1]` a
constant write. A pattern for the latter silently became one for the former, matching every
local assignment and no constant. A rule that says `is: constant` has already answered the
question, so the declaration seeds the substitution rather than a second mechanism being
invented for it.

**A capture in name position binds an identifier, not a node.** `$C` in `$C = [...]` and `$M`
in `$R.$M` are atoms Prism carries on the parent, so there is no node to classify. For those
the identifier's own spelling answers the only question available -- Ruby constants start
uppercase and nothing else does. Pinned by
`matcher::tests::is_constant_reaches_a_constant_assignment`.

*Reverses if:* the predicate set grows past what a closed enum can carry, at which point it
wants a general value-matching language -- which should be resisted, since it is how a
structural tool turns into a regex engine.

## D59 - `--diff` scopes a run to the lines a change touched
**Decided.**

`rwr check` on a codebase that has never run it reports every pre-existing site, which is
useless as a gate: a pull request adding three lines fails on two thousand it did not write.
`--diff` restricts both matching and rewriting to lines the change touched, which is what
makes the tool adoptable without a todo file to go stale — RuboCop needed
`--auto-gen-config` for the same reason, and that file is a liability the moment it exists.

**`--diff` is the uncommitted work; `--since REV` is three-dot.** `git diff main` compares
against main's *tip*, so anything main gained meanwhile is reported as though this branch had
written it. `main...HEAD` is the change this branch introduces. Verified against a diverged
branch: two-dot picked up an unrelated file committed to main, three-dot did not
(`cli_e2e::a_named_base_excludes_what_the_base_gained`).

*Amended by D68* — this was one flag, `--diff [<REV>]`, until the optional value was found to
swallow a following path.

**Overlap, not containment.** A match spanning a changed line and some unchanged ones belongs
to the change. Containment would let a one-line edit inside a multi-line expression escape the
gate.

**A git failure is an error, not an empty scope.** "No lines changed" and "git could not tell
me" produce the same clean exit otherwise, and only one of them means the tree is clean — the
same principle as D57's held-back rules.

**The repository is the one being scanned, not the one you are standing in.** `rwr check
~/other/repo --diff` asks git in `~/other/repo`. Using the process's own directory silently
scoped a run to a diff from somewhere else entirely, which is a wrong answer that looks
right.

*Reverses if:* nothing plausible. The scope is opt-in and the unscoped run is unchanged.

## D60 - The whole-repo hierarchy constructors are deleted
**Decided**, as cleanup rather than design.

`Hierarchy::build`, `from_files`, `from_files_counted` and `descendants_of` were superseded by
`reachable_from` (D52) and had no caller outside a test. They are gone, with the test and the
three imports that went with them.

Worth recording only for how it surfaced: `clippy` had been reporting them as dead for some
time, and a cached lint result hid it until an unrelated new module forced a full re-lint. A
gate that passes from cache is not the same as a gate that passes.

## D61 - Chained receivers resolve only when the chain carries its own answer
**Decided by measurement, and the measurement is mostly a negative result.**

`Widget.new.foo` and `thing.dup.foo` resolve; `user.account.foo` does not, and will not.

Three measurements across rails, discourse and mastodon, each of which changed the plan:

1. **The bucket is not one problem.** Chained receivers are 15.8-27.4% of call sites, but
   `X.new` — the case worth building first on intuition — is **under 4% of chains**.
   Everything larger needs a method's return type.
2. **Return types are mostly not in the syntax.** Only **2.3-4.5%** of method definitions have
   a last expression that resolves to a class. **Seventy percent end in another call**, so an
   index built from syntax recurses into more unknowns. That is not an implementation gap; it
   is what dynamic typing means.
3. **A quarter of the bucket is spec DSL.** `expect(...)` alone is 20-25% of every chained
   receiver in both Rails applications. Nobody narrows a rename by an RSpec matcher, so the
   headline percentage overstates the reachable problem badly.

So: build the free part, and stop. Constructors and identity methods (`freeze`, `dup`,
`clone`, `itself`, `tap`) need no index, compose recursively, and cannot be wrong. `then` is
excluded because it returns the *block's* value, and `presence` because it may return nil —
both would have been plausible-looking bugs.

**What this settles about DESIGN.md §6.** The no-Sorbet path was required to stand alone.
It does, for receivers named directly — locals, ivars, constants, `self`, constructors — and
it does **not** reach chained receivers. Those need a type source or they stay residue. The
honest default is residue: rwr does not match them, does not rewrite them, and reports them,
which is under-matching in the safe direction.

**A block parameter shadows the name it reuses** — amended. "Receivers named directly" was
implemented as a flat map from name to class, with a scope boundary at `def` and none at a block,
so `t = Widget.new; [Gadget.new].each { |t| t.display_name }` read the block's `t` as a Widget and
a rename of `Widget#display_name` moved the call. Ruby rebinds the name for the length of the
block; rwr kept the outer meaning. The same map also let an assignment *inside* a block leak out
of it.

The block's parameter names are now taken out of the map on the way in and put back on the way
out. This only ever **removes** a binding, so the worst it can do is decline a match — it cannot
claim a different class's, which is why it is safe to apply generally rather than narrowly.
Nothing in `locals` then knows what the block's `t` is, and the site lands in residue, which is
the honest answer: an array literal's element type is not something rwr reads.

Not a signature bug, though a signature is what made it dangerous. `params` is the only thing that
resolves a bare *parameter* at all (D62), so every parameter a signature types is a fresh name a
block can shadow — and deleting the `sig` from the fixture turned the wrong rewrite back into a
loud miss.

Measured, as an upper bound on the population: files where a block parameter reuses a name
assigned from a constructor anywhere in the same file — 70 of 3,254 on rails (79 names), 51 of
11,209 on discourse (60), 6 of 3,258 on mastodon (8). Counted per *file* rather than per method,
so the affected population is smaller still. The shipped rule pack's output over all three corpora
is byte-identical before and after, and `Guardian#can_see?` on discourse still reaches its 101
sites.

*Reverses if:* a repository carries RBS signatures or Sorbet RBI, which state return types
outright and turn the 70% into data rather than inference. That is the case for ingesting
them — a much stronger one than "it would help receiver narrowing generally", which this
measurement refutes.

## D62 - Sorbet signatures are read as a return-type index; RBI is not parsed
**Decided.** This is the narrow case D61 said RBS/Sorbet ingestion would have to make, and
it makes it.

D61 measured that syntax states a method's return type for only 2-4% of definitions, leaving
chained receivers unreachable. A `sig` block states it outright. On graph_weaver — a real
Sorbet project, `srb tc` in its Makefile — **64% of signatures name a class rwr can use**,
against 3.9% inferable from that repo's syntax. Sixteen times the per-method yield.

**No Sorbet, no RBI parser, no new file format.** A signature is ordinary Ruby: `sig {
returns(String) }` is a method call with a block, already in the tree rwr parses. The whole
feature is reading a shape out of an AST that exists.

**It composes with what was already there.** `p = P.new; p.widget.display_name` resolves the
local from its constructor, then the signature of `P#widget`. And implicit self — the largest
slice of the chained bucket at 53-66% — needs no resolution at all, because the enclosing
class *is* the receiver.

**Partial by construction.** `T.untyped`, `T.any(...)` and `void` name no single class to
dispatch on, so they yield nothing rather than a guess. `T.nilable(X)` yields X, because a
value that reaches a call site is not nil there. `T::Array[Widget]` yields Array: the element
type is erased, and what dispatches is the collection.

**Cost when a repository has no signatures: none, and measured.** The prefilter is `sig `
with the trailing space — the bare word occurs inside "design", "assign" and "signature", and
filtering on it parsed 1,584 files of Discourse to find nothing, 46% of that run. With the
space, Discourse parses zero files. Five runs each: 159-164ms with the signature pass against
172-185ms without, i.e. **slightly faster with it on**, because the pass faults the mmapped
pages in parallel before the scan needs them. The profile's phase table over-attributes here,
and reading it alone would have said the feature cost 190ms.

**The `T::` half of the prefilter is not free, and no local corpus has a signature at all** —
amended, correcting the paragraph above. "Discourse parses zero files" was true of the `sig `
finder alone; `T::` was added afterwards, for a `T::Struct` that declares typed fields with no
`sig` block. It is a raw three-byte search, so **any** constant ending in `T` followed by `::`
hits it: mastodon parses 240 files and finds nothing — every one of them `REST::…` — and
discourse parses 21, on `AST::` and `JWT::`. Measured at 2.6 ms of a 166 ms run on mastodon and
6.5 ms of 1.7 s on discourse; rails parses 0 files at 0.8 ms. A couple of percent, so the
prefilter stays as it is and the claim is what changes.

Worth recording beside it: **the three local corpora contain zero Sorbet signatures** — no `sig`
block and no `extend T::Sig` in any of rails, discourse or mastodon. That is the honest frequency
answer for this whole surface. Every correctness finding about it comes from fixtures, because no
corpus on this machine exercises it; the 64%/graph_weaver numbers above remain the only
measurement from a repository that actually uses Sorbet.

**RBI files are out of scope for now.** `sorbet/rbi/gems/*.rbi` describes *dependencies*,
which would reach a different and larger class of receiver, and `.rbi` is parseable Ruby so
the same machinery would work. It is not built because nothing has asked for it yet, and
gem-typed receivers are a different rule population from a repository's own classes.

**A signature's type is read where it was written** — amended, and it retires the claim this
decision used to close on: *"a wrong signature narrows to a class that simply does not match,
which under-matches rather than mis-rewrites."* That held only while a signature could not name
the **wrong** class, and D100 — which postdates this decision — made that possible by teaching the
call side to spell a constant whole and read it lexically. `sigs::receiver_type` was not part of
that change and kept doing the opposite: a `ConstantPathNode` became its last segment, a
`ConstantReadNode` was read at the top level. So `sig { returns(Helpers::Thing) }` narrowed a call
to the top-level `Thing`, `rwr rewrite 'Thing#display_name' -r label` moved it, and the program
raised `NoMethodError` on the next run — exit 0, the site in neither report. The same reading
reached `T::Struct` fields, `params(...)`, `T.class_of(...)`, and `type:` in a hand-written rule,
so `check` / `rewrite all` in CI carried it.

A signature's type is now stored **as written**, beside the class it was written in, and resolved
through `Hierarchy::written_at` at lookup — the same call `resolve_type` makes, because two halves
spelling a class differently is the whole of D100. `T::` is stripped first: it is Sorbet's type
language rather than a Ruby namespace, and what `T::Array[Widget]` dispatches on is `Array`.

The unit test pinned the bug rather than the rule — *"A constant path denotes its last name, as
everywhere else in rwr"* — and the one e2e test used top-level classes with unambiguous names, so
no fixture in the repo had a namespaced signature type and a namesake at once.

**And the index is keyed on the qualified defining class** — amended, the same split on the other
axis. The key's class component was `scope.last()`, the class's as-written last segment, and
`insert` overwrites, so `Alpha::Parser` and `Beta::Parser` shared one entry and the last file read
won. The answer therefore depended on **which unrelated files were in the run's path set** —
adding a sibling file changed a verdict elsewhere — and on their order within one file. The
realistic trigger is not two app namespaces but a `spec/` double sharing a class name with app
code, since signatures are read from every file in scope.

The lookups were already qualified wherever the caller spelled a receiver as a constant (that is
what D100 did), so one signature resolved for `thing.display_name` and not for
`Alpha::Parser.new.thing.display_name` in the same file. Both halves are one fix: `collect` now
names its scope with `matcher::scope_name_of` and keys on `matcher::enclosing_class`, and the
matcher's implicit-self, `self` and parameter lookups ask with the qualified name rather than the
last segment. A namespaced class whose short name is unambiguous still resolves, through the
hierarchy; where it is ambiguous the signature now declines, loudly, instead of guessing.

Falling out of the `self` half: `self.foo` inside `class << self` resolved to the `<<self` marker,
which is not a class name, so it was reported as unaccounted-for while the identical call written
without `self.` was rewritten (FOLLOWUPS item 4). `enclosing_class` drops the marker, so it now
resolves.

Every `sigs` unit test used a single class called `C` or `Row`, and the e2e test a single file, so
nothing in the suite had two classes that could collide.

*Reverses if:* nothing about the feature itself. A repository without signatures is unaffected,
and a type rwr cannot name still yields nothing rather than a guess. What has gone is the claim
that a wrong answer here is harmless.

## D63 - Three structural cuts in the scan, and the ones not taken
**Decided**, and every number here is five warm runs on discourse (11,006 files, 39 MB).

The pack went **970 ms to 565 ms, −42%**, and a rename 312 ms to 272 ms. Nothing clever
happened; three pieces of redundant work were deleted.

**One parse per generation, not per rule.** The scan reparsed every candidate file once per
rule, whether or not the previous rule had changed a byte. Measured first, with eight rules
that matched *nothing*: **~85 ms per additional rule**. One parse now serves every rule until
a rule actually rewrites something, at which point the bytes have changed and a reparse is
owed. Marginal cost per rule halved to ~40 ms.

**A per-rule literal gate.** The prefilter decided whether to *read* a file, using the union
of the set's literals — and then every rule walked the whole tree of every file that any rule
wanted. For a ten-rule pack that is nine wasted walks per file. Each rule now checks its own
literals first. Ten rules: 1,440 ms to 1,173 ms.

**A copy and a syscall per file.** `original` was allocated, copied into `current`, and never
read again — a redundant copy of every candidate file, up to 39 MB a run. And
`path.canonicalize()` ran for all 11,006 files to serve `--diff`, which is usually off; it is
resolved lazily now. 643 ms to 565 ms.

### Rejected, with the numbers

**Hoisting the pattern reparse.** Each rule reparses its own tiny pattern per file — 56,000
parses for an eight-rule run. Microbenchmarked at **57 ms single-threaded**, so roughly 7 ms
of wall clock across eight threads. Sharing them would need thread-local storage of a
self-referential parse, since `ParseResult` borrows its source and is not `Sync`. Not worth
it for 7 ms.

**Memory-mapping `find`'s reads.** `find` uses `std::fs::read` where `check` maps, and
scaling.md records mapping as a 28% win — so this looked like an oversight. It is not.
Measured both ways on discourse, same build, same warmth: `fs::read` **170-179 ms**, mapped
**181-187 ms**. Mapping is ~3% *slower* here.

The reason is that the 28% came from *reuse*, not from mapping. `check` reads every source
once and three phases consume it — hierarchy, signatures, scan — so the mapping is amortised.
`find` touches each file exactly once, and then mmap and munmap are two syscalls and a page
fault where a read is one syscall into a buffer. A win that came from an access pattern does
not transfer to a different access pattern, however similar the code looks.

**A multi-pattern matcher** — walk the tree once and match every rule simultaneously. This is
the only thing left that would attack the remaining `scan` cost, which is now genuine
matching work. Rejected on architecture rather than effort: it taxes the file rules are added
to, which is the highest-traffic edit in the project, and it buys a run already at 38% of
its budget.

### The targets are not lowered to match

Q7's ceilings stay at 250 ms / 500 ms / 1.5 s. A budget that tracks the best number ever
measured is not a budget — it is a ratchet that turns every ordinary regression into a
failure, and it would have to be re-derived after every change of this kind.

*Reverses if:* the pack grows enough that per-rule tree walks dominate again, at which point
the multi-pattern matcher stops being premature and its cost to rule-authoring is worth
paying.

## D64 - `contains:` relates a sub-pattern to the outer bindings
**Decided.** A pattern matches a *shape*; this is how a rule says "and somewhere inside it,
this".

```yaml
match: $R.each { |$X| $B }
where:
  $B: { contains: $X.$ASSOC.$FIELD }
```

**The agreement is the feature.** A containment that ignored the outer bindings would match
any call on anything inside the block, which is nearly vacuous. Metavariables shared between
the two patterns must refer to the same thing, so `other.customer.name` inside
`orders.each { |order| ... }` does *not* match.

**Agreement is by identifier where both bindings name one, and by span otherwise.** This is
the part that took a wrong turn first: in `$R.each { |$X| $B }` the outer `$X` binds the
block's **parameter** and the inner one binds a **read** of it. Same variable, different
nodes, different spans — and comparing spans said they disagreed, so nothing matched at all.

**What it costs.** Sub-patterns are prepared once per rule rather than per candidate match,
since preparing is a parse-and-retry loop. The search itself runs only on the bound subtree
of a match that already passed everything else.

**What it unlocked, measured.** `performance/possible-n-plus-one` narrows discourse's 637
`each`/`map` blocks to **51 candidates** — a 92% cut, and reviewable. About half are real:
`posts.map { |p| p.topic.category_id }` is a textbook N+1. The rest are conversion chains
like `names.map { |n| n.to_s.downcase }`, which the shape cannot distinguish.

This corrects an estimate made before building it, that a containment-only N+1 rule would
"flag every block" and be useless. Requiring two levels of reach *through the block's own
parameter* turns out to be a strong filter. The estimate was wrong in the useful direction,
and only measuring said so.

**What it still cannot do.** N+1 proper needs "and nothing upstream eager-loaded this", a
negative condition over a scope rwr does not analyse — usually a different method entirely.
So the rule ships as a lint that finds *candidates*, and says so in its own description.

**A note on YAML, because it bit.** `{ contains: $X.$ASSOC.$FIELD }` reads better than three
indented lines and needs no quotes -- `$` and `.` are ordinary characters. But inside a flow
mapping, `,` `{` `}` `[` and `]` belong to YAML, so `{ contains: log($A, $B) }` arrives as
`log($A`. That pattern then fails to prepare, and `contained()` was *swallowing* the failure
with `.ok()?` -- leaving a rule that ran clean, matched nothing, and said nothing. It now
refuses at exit 3 and names the cause.

The general lesson is not about YAML. A constraint that cannot be built must not degrade into
a constraint that is never satisfied, because the two are indistinguishable from the output
and only one of them is a bug.

*Reverses if:* nothing. It is opt-in per constraint and costs nothing where unused.

## D65 - ERB is parsed by stitching its tags into one Ruby program
**Decided**, after measuring the alternative first.

**A tag on its own usually does not parse.** `<% posts.each do |p| %>` opens a block that
`<% end %>` closes three tags later. Across discourse and mastodon, **60%** of tag bodies
parse standalone; the failures are exactly the control-flow halves.

**Stitched in document order they are one program, and 95% of templates parse** — 159 of
168. That is the measurement the whole feature rests on, and it was taken before any of it
was built.

So: extract each tag body with its template byte range, join them, parse the result, and keep
a fragment map. Matching, residue and rewriting all run on the Ruby; every edit is mapped
back through the map to the template it came from.

**An edit spanning two tags is refused.** Those bytes include template text that is not Ruby
at all, and splicing through them would put HTML inside an expression. It is rare — an
expression seldom spans two tags — and refusing is the only safe answer.

**A template that does not stitch falls back to the text search**, which already existed and
already says it is weaker. On discourse 114 of 124 templates parse and 10 fall back. On
mastodon almost everything falls back, because mastodon is Haml.

**Measured payoff.** For a rename of `User#name` over discourse's `app/`: 53 occurrences
found by *parsing* templates against 49 by text. More than half the template account is now
real evidence rather than a string that looked right — and the parsed half can be rewritten,
which the text half never could.

**Naive by design.** The template pass re-translates per rule rather than threading a live
map through the rewrite loop. There are a few hundred templates and they are small; the
simple version costs nothing worth the complexity.

*Reverses if:* nothing here. Haml wants the same treatment and is a separate job — its Ruby
is line-oriented rather than delimited, so extraction is a different problem.

## D66 - An empty template is a deletion, and deletion means the unit
**Decided.** `-d`, `-r ''` and `rewrite: ''` are three spellings of one mechanism, because
one mechanism is easier to trust than three.

**Deletion means the *unit*, not the node.** Removing only a method's own bytes leaves its
doc comment stranded above a blank gap, which is not what anyone means by deleting a method.
The unit is the match, the comment lines written directly above it, its own line, and one of
the blank lines that separated it from its neighbours -- so the survivors stay spaced exactly
as they were. `unit_for` already computed this for sequence sorting (D35); deletion reuses it.

A comment block belonging to the *neighbour* is not taken: the walk upward stops at the first
line that is not a comment, and a blank line is not a comment.

**A partial match refuses.** This is the important half, and the naive version got it wrong
in the worst possible way. Deleting `a.display_name` from `x = a.display_name` leaves `x = `,
which then swallows the line below into `x =   y = 2` -- **valid Ruby, wholly wrong, exit 0**.
That is the clean-confident-wrong failure this whole design exists to prevent, and it was
sitting in the first working version until a test caught it.

So a deletion whose match does not occupy whole lines of its own is refused
(`Refusal::PartialDeletion`, exit 5), and the file is left alone. Pinned by
`cli_e2e::delete_refuses_a_partial_match`.

*Reverses if:* nothing. Deleting a sub-expression has no correct answer to fall back on --
there is no "smaller" thing to do than refuse.

## D67 - Comments are reported, never matched or rewritten
**Decided.** The question was whether rwr can match and rewrite comments. It reports them
instead, and the distinction is the product.

**The gap was real.** Renaming `Account#display_name` left `# Returns the display_name for
the header.` behind and rwr said *nothing at all* — comments are not in Prism's tree, so
neither the matcher nor the residue pass saw them. A report that claims to list what was left
over was silently omitting a whole category.

Fixed: comments get their own pass, scoped by position. A comment has no place in the tree to
read its lexical scope from, so the innermost class or module whose span contains it supplies
one — without that, every comment would escape the class scoping that keeps the rest of the
report readable. On discourse, renaming `Topic#slug` finds 3 comment occurrences, all
genuinely stale; renaming `User#name` finds none, because the scoping holds.

**Matching stays off, deliberately, and this is the whole thesis.** `rwr 'return nil'` finds
22 sites on rails where ripgrep reports 40, because comments and strings are not code. A
matcher that read comments would be ripgrep with extra steps.

**Rewriting stays off for a different reason: it would be a guess.** A name in prose may be a
reference, an example, a changelog entry, or an ordinary English word. `# See also
#display_name on Company` is about a *different class* and must not change; `# Returns the
display_name` must. Nothing in the text distinguishes them, and rwr does not guess.

Reporting is a fact and rewriting would be a guess, so rwr reports — and having named the
exact lines, the manual fix is cheap. That is the same trade the whole residue design makes.

*Reverses if:* never for matching. For rewriting, only if a rule could express *which* prose
mentions it means, which is a natural-language problem rather than a structural one.

## D68 - `--diff` and `--since` are two flags, and a path may name its lines
**Decided.**

D59 shipped one flag with an optional value, `--diff [<REV>]`. A flag that *may* take a value
consumes the next token whatever it is, so `rwr check all --diff app/` built the revision range
`app/...` and failed inside git. The bug was reported against the opposite ordering; the order
the `--help` usage line implies (`--diff` last) always worked, which is a good illustration of
how badly an optional-value flag reads.

**The fix is to remove the optionality, not to disambiguate it.** `--diff` now takes no value
and `--since REV` requires one. A flag taking zero arguments cannot consume the next token; one
taking exactly one always does. No token's role depends on what it looks like, so nothing has to
probe the filesystem to decide — which is the guess D31 already refused for `-r`. Requiring
`--diff=REV` would have worked too, but two flags keep the space-separated spelling and make the
combination below expressible.

**Together they mean the merge base against the working tree.** `--since main` is
commit-to-commit, so uncommitted work is silently outside it — measured, not assumed:
`git diff --unified=0 main...` omits an unstaged line that `git diff $(git merge-base main HEAD)`
reports. `--since main --diff` is "what this branch introduces, including what I have not
committed", which is what a human at a terminal usually means and which one flag could not say.

**Untracked files are in the uncommitted scope.** `git diff` cannot see a file git is not
tracking, so a brand-new file full of violations reported as a clean tree — the pre-commit case
failing exactly when a change is largest. `git ls-files --others --exclude-standard` folds them
in, every line of a new file being a new line.

**A path that does not exist is an error.** `rwr check all app/typo` exited 0 and reported a
clean tree; in CI that is a green gate that checked no files at all. This is the same vacuous
pass that ruled out inferring a default branch (below), and it is now exit 2.

**`PATH:N` and `PATH:N-M` name lines directly.** The same scope git produces, supplied by hand.
rwr already *prints* `file:line`, so an output line pastes back in as an input. A filename that
genuinely ends in `:3` is the fallback reading rather than a coin flip, and when neither reading
exists the error names both. Mixing a bare path with a scoped one is refused: a `Changed` covers
the files it names and nothing else, so `app/ lib/x.rb:3` would check three lines and call `app/`
clean. Combining it with `--diff`/`--since` is refused for the same reason — two answers to which
lines to check, and picking one silently is how a scoped run becomes an unscoped one.

**Rejected: inferring the default branch.** `--diff` could have defaulted to
`origin/HEAD...HEAD`, saving the four characters of `main`. Measured: `origin/HEAD` is present in
all seven local repos here, and *absent* after a `--single-branch` clone — which is
`actions/checkout`'s shape, so it fails in CI, the one place it would matter. CI does not need it
either, since a pull-request gate is handed `$GITHUB_BASE_REF`, and that is *more* correct than
the default branch for a PR targeting a release branch or a stacked PR. The fallbacks are worse:
guessing `main`-then-`master` picks silently wrong in a repo that has both — a wrong scope with a
clean exit, which is the failure this decision spends its length avoiding. It also has nowhere to
live: hanging it off bare `--diff` would turn a pre-commit hook's scope from "the three lines I am
about to commit" into "everything across ten commits", silently.

*Reverses if:* `--since main` proves to be typed often enough to want a spelling that infers the
base — in which case it wants its own flag, taking no value, reading `origin/HEAD` only and
erring when that is absent rather than guessing.

## D69 - Fixtures live in the rule file, and `rwr test` runs them
**Decided.**

A hand-written rule had nothing pinning its behaviour: the shipped pack changed shape between
two releases, which is reasonable for an actively developed tool, but it means a user's own rule
can start doing something different after an upgrade and say nothing. A rule now carries
`tests:` -- an input snippet and what should happen to it -- and `rwr test` checks them.

**A verb, not a flag on `check`.** The object is the *rule*, not a codebase: `find`, `check` and
`rewrite` all take (rule, codebase) and act on code. As `check --test` it would have had to
reject the PATH positional plus `-p`, `--include-vendored`, `--diff`, `--since`, `--ruby`,
`--unsafe`, `-r` and `-d` -- two thirds of the surface -- because fixtures walk nothing. A flag
that invalidates most of its siblings is a verb wearing a flag's clothes, and D29 already
refused the same shape pointing the other way (`--write`/`--dry-run` on one verb). Overloading
`rwr check rule.yml` was ruled out separately: with no PATH it already means "check the current
directory", so fixtures would have silently changed an existing command's meaning.

**This is not a per-rule option (D57).** An option parameterizes behaviour and needs defaults
and a merge order; a fixture parameterizes nothing and cannot change what the rule does to any
file. It is a falsifiable claim *about* the declared behaviour, beside the declaration for the
same reason `unsafe:`'s reason is. D57 is strengthened rather than bent: the rule is now also
its own proof.

**A case that asserts nothing is unrepresentable.** `input:` alone, `output:` together with
`unchanged:`, `unchanged: false`, and `finds:` on a set that rewrites are all refused at load
(exit 3). The whole value of a fixture suite is lost the moment a case can pass without
claiming anything.

**An unparseable snippet fails; it is not skipped.** In `check`, skipping a file that does not
parse is the contract. Here the identical behaviour would make a typo'd snippet -- the
commonest fixture bug there is -- pass every negative assertion vacuously. This is the same
family as the nonexistent path that exited 0 (D68): a green result that checked nothing.

**A set with no fixtures exits 2 rather than passing.** For the same reason, and the untested
rules are named rather than counted so a partly-covered pack cannot read like a covered one.

**Gates do not apply.** `unsafe:` holdback and `ruby:` version checks are application-time
policy about *whether* to run a rule; a fixture tests what it does. Without this, most of the
interesting pack would be untestable without a flag, and the flag would be D57's disease.

**A case runs the whole document's rule set**, not the single rule its `tests:` key sits on.
D54 makes the file the unit of identity, and a `method:`/`rename:` pair expands to several rules
that only mean anything together; per-rule execution would test a mode that never occurs in
production, which is the drift this feature exists to kill.

*Reverses if:* fixtures prove unable to express the context-dependent rules that matter --
`type:` narrowing and `scope: inside:` both need the snippet to carry a class or an assignment,
and if authors find themselves unable to write those snippets, the answer is a declared context
block rather than abandoning the feature. Deliberately not built yet: two cases is not a
pattern.

## D70 - `-e` reports why a candidate was declined
**Decided.**

`--explain`'s own help had said it explains "which constraint rejected a candidate" since it
shipped, and it did not: a site declined by `type: Widget` produced no output at all. The
matcher computed the reason -- `Verdict::BadBinding` drives the rebind loop (Q13) -- and threw
it away once rebinding was exhausted. The work was surfacing it, not deriving it.

**A scoped `-e`, not a new verb.** `rwr check r.yml app.rb:5 -e` is the rule-authoring loop, and
both halves already existed: line addressing from D68 and a global `-e`. A `rwr why` verb would
duplicate scoping, rule loading and output framing to deliver what two orthogonal features
compose into.

**Behind the flag, deliberately, and this is not a breach of principle 3.** Residue reports
unconditionally because it is the account of what rwr *could not see*. A rejection is the
opposite: a site the rule correctly refused, and the report says so. Detail about correct
behaviour is debugging; the blind-spot account stays unconditional.

**The distinction worth the whole feature is `Type { resolved: None }`.** Receiver narrowing is
conservative -- a receiver rwr cannot resolve does not match -- which makes "could not resolve
this at all" and "resolved to the wrong class" different problems with different fixes. They
were indistinguishable, and the first is the most-documented source of surprise in the design.
A third case joins them: resolved to the right class, but as the other of instance/class than
the rule means.

**A rule bug is no longer a scope miss.** `verdict()` returned `WrongScope` for a constraint
naming an unbound capture and for a `contains:` that failed to prepare. Both are pre-validated
by `Rule::validate`, so reaching them means the pre-validation has a hole -- and reporting them
as a scope miss sent an author looking at their `scope:` for a typo'd `where:` key. They are
`Verdict::Bug` now, reported as constraint `rule-bug`.

**Rejections are buffered per candidate and discarded when one binding works.** A node may admit
several bindings and only a later one may satisfy the rule; a site that ultimately matched has
nothing to explain, and reporting the attempts would make successful backtracking look like
failure.

**Report schema 3.** `rejections` is absent without `-e` rather than empty: nobody asking is not
the same as nothing being declined, which is the same present-versus-absent convention `residue`
already uses. One schema number across the CLI contract rather than one per command, since the
field names are shared.

*Reverses if:* a repo-wide `-e` proves too loud to use -- the obvious next move would be a cap
like residue's, but rejections only exist where a pattern matched structurally and a constraint
refused, so the volume is bounded by how narrow the rule already is.

## D71 - An accepted finding is one concept; a predicate is not a suppression
**Decided.**

Two requests -- a baseline file and inline directives -- are two spellings of one thing, an
*acknowledged* finding: "this is real, I have seen it, stop failing on it." They share one
engine, one report shape, and one rule: **a suppression whose finding is gone is itself a
finding.** A mechanism that can silence a run must never be able to silence itself, which is
exactly how RuboCop's todo file became a permanent monument.

A `where:` predicate is deliberately outside this system. It says the finding was *wrong* -- the
rule over-matched -- so a predicate-excluded site is not counted, not reported, and not debt.
The teaching rule, one sentence: **narrow before you suppress; if you would have to explain why
the finding is wrong, fix the rule.**

Four ways a finding can stop failing a run, each canonical for one situation:

| You believe | Mechanism | Lifetime |
|---|---|---|
| The finding is wrong | a `where:` predicate (`name_not:`) | permanent, portable to every repo |
| Touched code must be clean | `--diff` / `--since` | per run, no state |
| Existing stock accepted, new ones not | a baseline | temporary, drains |
| This one site is a deliberate exception | `# rwr:ignore` | permanent, visible at the site, reviewed with the code |

Cutting any one pushes its case onto a mechanism that serves it badly: without the baseline,
adoption means a 2,000-line cleanup PR; without directives, permanent exceptions live in the
baseline, invisible at the site and guaranteeing it never drains.

*Reverses if:* the two suppression surfaces develop genuinely different needs -- per-site expiry
dates, say -- at which point the shared engine is the wrong unification and they should be split
honestly rather than parameterized.

## D72 - Directives are node-scoped, rule-named, and never touch residue
**Decided.** Amends D67.

`# rwr:ignore <rule-id>`, trailing on a line or leading above one.

**D67 said comments are never matched or rewritten, and it stands.** Its prohibitions are on
treating comments as *code* (matching them is ripgrep with extra steps) and on rewriting prose
(which mention is meant is unknowable). A directive addressed to rwr is a third category:
instructions, not prose. They are read, never matched, never rewritten, and never counted as
residue. **Directives suppress findings and edits; they cannot touch the residue report**, which
is the account of blind spots and is the product.

*Amended: "never counted as residue" was an intention, not a fact.* The residue pass read every
comment as prose, so a directive was reported as `comment` residue — and because a directive
names the id it suppresses, `# rwr:ignore Account#display_name` reported *itself*, raising the
headline blind-spot number by one and labelling itself as something a human should review. It
could not be drained without deleting the suppression it documents. Both passes now read a
comment through one predicate, `suppress::is_directive`, so neither can decide it is an
instruction while the other decides it is prose. A *malformed* directive is still an instruction:
it names no rule and is reported as malformed, but it is no more prose than a well-formed one.

**The unit is the node, not the line.** A directive attaches to its own line when code precedes
it and otherwise to the next line carrying code (comment lines skipped so it reaches past a doc
block; a blank line ends the search, per D35's adjacency). It then covers the *outermost node
starting on that line*. Line scoping was implemented first and was wrong in the common case: a
directive above `def three` covered only the signature while the violation sat in the body, so
it suppressed nothing and reported itself stale. Line scoping in a structural tool leaves the
whole advantage on the table -- rwr has the tree, and no line-based tool can offer this.

**Nested directives: the narrowest covering one takes the finding.** Resolution was document
order, and a directive above a `class` always precedes the one at the site inside it -- so the
broad one absorbed the finding and the specific one was reported stale, "delete the comment".
That is the comment documenting the actual exception, and deleting the broad one later would
then have *widened* the blind spot instead of narrowing it: the site it covered by accident is
not the site anyone wrote it for. Width ties fall back to document order, and only arise for
directives on the same statement, where either answer is the same answer.

**No block form.** A `disable`/`enable` pair with a forgotten terminator silently suppresses the
rest of a file, which is the invisible blind spot this tool exists to refuse. A mandatory
terminator only converts that into "hope the reviewer notices it is 400 lines down". Node
scoping gets the useful part of a block with nothing to forget to close.

**A directive in a template is reported, never honoured.** The template pass ran its own matcher
loop and never read directives at all, so one in an ERB or Haml file neither suppressed nor was
reported stale, unknown or malformed, while `rewrite` edited the site anyway. Both halves missing
is the outcome this decision exists to forbid.

Reporting is the whole of the answer, because honouring cannot be stated honestly. ERB is matched
by stitching its tag bodies into one Ruby program, which discards the template's line structure:
two tags six lines of HTML apart become adjacent lines, so the node scoping above would attach a
directive to a subject the author cannot see it next to, and D35's "a blank line ends the search"
has nothing left to mean. Haml and Slim are never parsed at all, so there is no node to scope to.
Honouring it in the one dialect where the machinery happens to reach would be a rule nobody could
state, and the two dialects would disagree silently.

*Amended by D147:* in ERB a directive is honoured, scoped to a template line rather than a
stitched statement -- a rule that can be stated. Haml and Slim stay report-only.

They are read as text rather than through each dialect's comment syntax -- three re-derivations
is the cheap check that drifts from the expensive one -- so a bare mention of the marker in
rendered prose is reported too. That costs a line of stderr; the other direction costs the silence.

**Rule ids are mandatory.** A bare `# rwr:ignore` is a blanket blind spot that no staleness
check can audit, so it is reported as malformed and suppresses nothing. A directive naming a
rule outside the current run is left alone: it belongs to another pack, and it is neither
honoured nor stale. A bare-pattern run has no id and is not covered -- suppression is for
standing enforcement, and an ad-hoc query is exploration by someone who typed the pattern
seconds ago.

**`rewrite` honours directives identically to `check`**, because `check` is the preview of
`rewrite` (D29) and a preview that disagreed would be a lie. *Amended: they did disagree.* A
directive accepting one end of a rename let `rewrite` write the other end and exit 0 while `check`
exited 1. D110 resolves it by refusing that run from both verbs. Draining is spelled by fixing the
code, not by a flag. Deletion (D66) takes a directive with it for free: a trailing one is on the
match's own line and a leading one is a comment directly above, both already inside the unit.

**Stale directives are reported, not failed.** The count and the sites print unconditionally,
never behind `-e`. They do not set the exit code: a stale directive cannot keep silencing
anything -- its finding is already gone -- so what remains is tidying, and tidying should not
block a commit. The recorded tradeoff is that nothing then *forces* the drain, which is the
mechanism by which todo files calcify; the self-expiring scope means a stale directive is inert
rather than dangerous, so the failure mode is clutter rather than silence.

*Reverses if:* real packs show a legitimate need for a wider-than-node exception that neither a
predicate nor a baseline serves -- the evidence would be users stacking many identical
directives in one file -- or if stale directives accumulate in real repos, in which case failing
on them is a one-line change and should be an amendment here rather than a flag.

## D73 - Derived fields are not syntax
**Decided.** Amends D36.

D36 made equality "variant + atoms + children", and `generated::atoms` emitted every `constant`
field Prism exposes. `locals` is one of those — the local-variable symbol table Prism attaches
to each node that opens a scope — and it is *derived from* the body rather than written by
anyone. Comparing it meant a pattern matched only bodies whose local set was identical to its
own, so `def foo; $B; end` matched a method with no locals and declined every method that
assigned one. The flagship one-line rename worked on one-liners and silently reported real
methods as residue.

**The failure was invisible in every direction that usually catches things.** The rename
reported the definition it declined, so it was honest; the testbed scored 7 of 7 because its
`Account#display_name` happened to be a single expression; and the pack's fixtures were all
one-liners. A corpus written from the Ruby side still missed it, because "a method with a
variable in it" is too ordinary to think of as an edge case.

Derived fields are excluded at the generator (`script/gen-compare.py`, `DERIVED`), not filtered
at the comparison site, so the exclusion is visible in the generated source rather than hidden
behind a runtime check.

**A lone metavariable in a body position binds the whole body.** Not an exception to D32's "one
node": a Ruby body holds a statements sequence and that sequence *is* one node. Comparing the
two sequences child by child was the second half of the same bug.

Measured before shipping, across ~/code/lib/ruby: 1,051 sites to 1,054, with nothing lost. A
correctness fix to a matcher should widen strictly and slightly; a large delta would have meant
the fix was wrong.

*Reverses if:* a field in `DERIVED` turns out to carry meaning a pattern should be able to
match. The test to write first would be the one showing two programs that differ only in that
field and should not be equal.

## D74 - Singleton context is inherited, and a subclass definition is the report's business
**Decided.**

Two faults from one corpus, both in the receiver narrowing that is rwr's headline claim.

**`class << self` puts its whole body in singleton context.** `walk` computed the flag as "does
this `def` have an explicit receiver", which cleared it on entry to every method *inside* a
singleton class. The definition rule additionally left `scope.singleton` unset. Together an
instance rename declined the `class << self` definition (correct, once the rule constrained it)
and then rewrote the call sites inside its sibling methods (wrong) -- introducing a
`NoMethodError` into a class method the rule had just correctly refused to touch. The pairing is
the worst available: a wrong rewrite, in the one place the tool had demonstrated it knew better.

A `.` rename had the mirror fault, missing the definition entirely, because `def self.name` is
not the only spelling of a class method. The expansion now carries both.

**`subclasses: true` was honoured by the matcher and ignored by the report.** `residue::scoped_to`
kept a `Definition` only when its lexical scope literally contained the anchor class, so an
override in a subclass -- the one occurrence *guaranteed* to break, since a rename that misses it
ships a `NoMethodError` -- was dropped from the account. Definitions in descendants are now kept.

*Reverses if:* nothing plausible for the singleton half. For the subclass half, if descendant
definitions prove noisy on a wide hierarchy, the answer is to rank them rather than drop them --
an override the rename did not reach is the highest-value line in the whole report.

## D75 - The testbed scores on a ratchet
**Decided.**

The corpus states what *should* happen, derived from Ruby semantics, so it necessarily describes
behaviour the tool does not yet have -- the original scored 2 of 7 and that was the point (see
`testbed/README.md`). Asserting perfection makes the suite permanently red and blocks every
commit; deleting the failing cases throws away the only honest measurement there is.

So the scorers pin today's number and fail on regression, and the assertion that recall
*improved* is also a failure -- it says "lower the constant to lock it in". A gap that quietly
closes and is not recorded can quietly reopen.

Every outstanding gap is named in the test, with its cause. The current ones share a root:
`scoped_to` compares scope names literally and the hierarchy carries `class X < Y` links only, so
anything a module contributes -- a concern's `included do`, a `prepend`ed override, a `refine`
block -- has an enclosing scope that never equals the anchor class. In Rails a large share of a
model's methods live in concerns.

*Reverses if:* the constants stop being lowered. A ratchet nobody tightens is a todo file with
better manners, which is exactly what D70 was written to avoid.

## D76 - The hierarchy records mixins, not just superclasses
**Decided.**

`class X < Y` was the only relation rwr knew, which answers "what is this class" and not "where
else are its methods written". In Rails the second question matters more: a concern, a
`prepend`ed patch and a refinement all put a method on a class without either file naming the
other in a superclass line. Every one of them was dropped from the residue report, and the
report said nothing about dropping them.

`Hierarchy` now carries `include`/`prepend`/`extend`/`refine` edges alongside superclass links,
and `residue::scoped_to` asks `contributes_to` as well as `descends_from`. `refine C do` is
recorded inverted -- the argument is the host, the enclosing module the contributor -- because
that is the direction the relation actually runs.

**The prefilter that fed it was the real bug, and it had been hiding behind a comment.**
`reachable_from` only parsed a file containing both `class` and `<`, which was exact while the
hierarchy held superclass links and wrong the moment it held mixin edges: `Account.prepend(Audit)`
contains neither word. The testbed's own patches file passed anyway -- because a *prose comment*
in it reads "Neither module names Account in a `class X < Y` line". The sentence asserting the
module never writes `class X < Y` was the literal reason the file was admitted to the scan.

That is worth recording beyond the fix. The corpus was green, the feature was broken, and the
thing bridging them was English. A ground-truth corpus can be right about what *should* happen
and still pass for a reason unrelated to the mechanism under test -- so when a fixture passes
and a minimal reconstruction of it does not, the reconstruction is the honest signal.

*Reverses if:* mixin edges prove noisy enough to bury the report on a wide corpus. Measured on
discourse the widening cost 10 ms of hierarchy time and changed no rewrite -- `contributes_to`
is consumed only by the report, and the matcher still uses `descends_from` alone.

## D77 - A Ruby file that does not parse is named
**Decided.**

Skipping an unparseable file is the contract (D-nn) and saying nothing about it is not.
Templates were counted in `templates_skipped` from the day they were searched; Ruby that failed
to parse had no counterpart, so a generator template under `lib/templates/` with a `.rb`
extension -- or any broken file -- contributed zero matches, zero residue, and no mention, with
the run exiting 0. A filter that over-fires is indistinguishable from a quiet corpus, which is
the failure class this codebase produces; this was that failure with the reporting half simply
absent.

**Only files that could have contributed are listed.** A broken file with no mention of the
anchor is declined by the prefilter before any parse is attempted, and naming those would bury
the report under every unparseable file in a repository -- which is the same lie in the other
direction.

*Reverses if:* nothing plausible. The count is small by construction and the field is additive.

## D78 - An active refinement refuses the file
**Decided.**

`using M` makes a refinement of the target class intercept exactly the call a rename would
rewrite. Rewriting it routes around the refinement: the class gains the new name, the refinement
keeps defining the old one, and the call silently stops being refined. No exception, nothing
that fails to parse, and `verify` passes -- the same "working code, changed behaviour" shape as
a rename colliding with a local, and the only unrecoverable outcome rwr has.

**Refuse the file, do not downgrade the rewrite to a report.** A refusal is loud, leaves every
byte alone, and costs a round trip; the alternative silently produces a file that runs and is
wrong. This is principle 1 applied where it matters most.

**Scoped to activation, not to existence.** A refinement nobody `using`s is inert, so a call
really does dispatch to the class and renaming it is correct -- verified both ways. Refusing on
the mere presence of `refine C do` anywhere would decline work that is perfectly safe, which is
the cost of getting the scope wrong in the other direction.

*Reverses if:* per-file granularity proves too coarse. `using` inside a class or module body
scopes to that body, so a file could in principle be part-refined; rwr refuses the whole file
today. Narrowing that is a precision improvement, not a correctness one.

## D79 - A rewrite that would shadow a local refuses
**Decided.**

Renaming `Account#display_name` to `full_name` in a scope that already had a `full_name` local
produced `full_name = full_name if profile?`. Valid Ruby, quietly evaluating to the local's
current value, passing the reparse check, reported by nothing. Every other defect this project
has found was a miss, a refusal, or noise; this one shipped code that ran and was wrong.

**The check is general, not rename-specific.** A rule's template may introduce identifiers its
pattern did not have; if one of them is already a local where the edit lands, the rewrite
collides. Comparing `prefilter::required` over pattern and template gives the introduced set for
free, so any rule gets this, not just `method:`/`rename:`.

**Prism's local table answers it exactly.** D73 removed `locals` from *equality*, because it is
derived rather than written and comparing it made a pattern match only bodies whose locals
matched its own. It is still the right answer to a different question -- "is this name already
taken here" -- and using it for that is not in tension with D73.

**Per scope, not per file.** Locals belong to the method that declares them. A file-level check
would be safe and far too blunt: the target of a rename is usually a short ordinary name, and
refusing every file that happens to contain it elsewhere would decline most of the work. Verified
both directions, and measured across ~/code/lib/ruby: zero refusals, 532 files and 1,054 sites
unchanged.

*Reverses if:* nothing plausible. The alternative to refusing is writing code that runs and is
wrong.

## D80 - The diff carries the same body rule as the matcher
**Decided.**

D73 let a body-position metavariable bind a whole body, and stopped at the matcher. That was
half a rule. `rewrite::structural_diff` compares the pattern against the template *and* the
target, and it had its own discriminant check -- so a `def` carrying `rescue`, whose body is a
`BeginNode` rather than a `StatementsNode`, was called diverged there even once the matcher
accepted it.

The consequence was worse than the original miss. The diff localized to the whole `def` and
emitted a second, wider edit alongside the correct one; the planner drops a contained edit
(D15), so the correct edit was dropped and the wider one applied -- and its text was the
original, so the file did not change while the run reported "rewrote 1 site" and exit 4, asking
to be run again forever. A silent miss became a loud lie.

**A matching rule that lives in two places must be written in both.** The matcher and the diff
each decide what "the same subtree" means, and they were allowed to disagree. Both now recognise
a lone body-position placeholder; the comments point at each other, because the failure mode
when they drift is not a failed match but a corrupt plan.

**Found by fixing the matcher and measuring the result rather than assuming it.** The first
attempt at D73's twin was reverted precisely because the rewrite path misbehaved, and the gap
sat recorded for a day until the splice side was understood. Reverting a fix that half-worked
was the right call: a reported miss is strictly better than a retry loop that lies about its
work.

*Reverses if:* nothing plausible.

## D81 - The testbed scores per file, not by total
**Decided.**

`every_site_that_must_change_changed` compared the total rewrite count against the number of
`GT:rewrite` markers, and passed at sixteen while two errors cancelled: a class nested inside
`class Account` was being rewritten as though it were Account (two sites it should not have),
and two definitions were being declined -- an arity-drifted override and a `rescue`-bearing body.
Sixteen expected, sixteen counted, both halves wrong.

A total is the one number that can be right while nothing else is. The check is per file now,
with the two known divergences named in the test rather than absorbed into a sum.

*Reverses if:* nothing plausible. Per-site would be better still; per-file is what the report's
shape supports today.

## D82 - A class is its qualified name, and nesting is not membership
**Decided.**

`scope: inside: Account` matched if *any* enclosing scope was called `Account`, and a scope name
was Prism's `name()` -- the last segment. Two faults from one shortcut:

- `class Account; class Row` declares `Account::Row`, a different class that does not inherit
  from `Account`. Its code was rewritten as though it were Account's. So was
  `module Billing; class Account`, which shares nothing with the top-level `Account` but a word.
- `class Account::Exporter` came back as `Exporter`, so nothing connected it to `Account` and a
  rule naming either spelling missed it.

A scope entry is now the constant *path*, and `inside:` compares against the innermost class's
fully-qualified name. `inside: Billing::Account` reaches the class it names; `inside: Account`
does not.

**A singleton body stays transparent.** `class << self` opens a context, not a class, so the
enclosing class is still the one that counts -- otherwise a class-method rename would lose every
definition written that way.

**Both directions were errors, which is what showed the question was never decided.** A rule that
over-matched *and* under-matched from the same shortcut is not a tuning problem; it is a missing
definition of what a class is.

*Reverses if:* users writing `inside: Account` inside a namespaced app expect it to mean
`Billing::Account`, the way Ruby's own constant lookup would. That is a real argument, and the
answer would be lexical resolution rather than a suffix match -- guessing which `Account` was
meant is exactly what this decision removes.

## D83 - `(*$P)` means any parameter list, including none
**Decided.**

An override whose arity has drifted from its parent's -- `def display_name(format = :long)` over
a zero-arity parent -- is ordinary legacy inheritance and was unmatchable by any spelling. A
definition pattern with no parameter list matched only a definition that had none; `def
foo(*$P)` matched nothing, because in a *parameter* position `*$P` is a real Ruby rest parameter
rather than the sequence placeholder it is in an argument list, so the splat machinery never
applied.

A lone rest-placeholder now means "any parameter list", and absorbs an absent one -- Prism gives
a zero-arity `def` no `ParametersNode` at all, so the pattern carries a child the target lacks.
The rename expansion uses it, which turns the one occurrence *guaranteed* to break into a
rewrite rather than a residue line.

**Three places had to agree, and getting two of them right produced a wrong rewrite.** The
matcher binds it; `match_children` lets it absorb nothing; `rewrite::align` carries it across so
the diff stays minimal. With only the first two, the zero-arity case fell through to whole-node
re-rendering and emitted `def full_name()` with the body reflowed. With the matcher rule left
unconstrained, it bound the `self` receiver of `def self.foo` and an *instance* rename renamed a
class method -- the one thing receiver narrowing exists to prevent, reintroduced by a fix.

Both were caught by the testbed within a minute of being written, which is the argument for
ground truth that scores per file: the second would have been invisible in a total.

*Reverses if:* nothing plausible. The spelling was already the one users would guess.

## D84 - A constant list of symbols is a name table
**Decided.**

`COLUMNS = %i[display_name email].freeze`, read back through `public_send`, is the most ordinary
dynamic reach a legacy exporter has, and it is stated entirely in literals -- nothing about it
needs inference. It was dropped from the report because residue labels a symbol by the call it
is an argument to, and these are an argument to nothing: the array is `freeze`'s receiver, or the
constant write's value.

A constant write now labels its own subtree, so those symbols are a reach like any other symbol
handed to something.

**Measured before shipping, because a heuristic that widens the report is a precision cost.** On
discourse's `app/`, a real rename went from 832 residue entries to 840 -- eight more, one
percent -- and it closed the last recall gap on the testbed. A gap worth one percent.

*Reverses if:* the ratio goes the other way on a corpus with large constant tables of
non-method symbols. The measurement is cheap to repeat and the rule is one match arm.

## D85 - `send` with a literal name is a call; with a computed one it is a caveat
**Decided.**

`account.send(:display_name)` was reported rather than rewritten, on the reasoning that dynamic
dispatch cannot be proved. That reasoning is right about the *name* and wrong about this case:
the name is a literal sitting in the source, and the only open question is which class receives
it -- which is exactly the question receiver narrowing already answers for `account.display_name`
two lines away. Declining it was a limitation, not a judgement, and it left the user to hand-edit
a call rwr could prove.

The rename now covers `send`, `public_send`, `__send__`, `try` and `try!`, with a symbol or a
string, under the same receiver constraint as an ordinary call. `unknown.send(:display_name)` does
not resolve and is reported, exactly as `unknown.display_name` would be.

**A corpus fixture had recorded the limitation as its expected output.**
`corpus/006-metaprogramming-residue` asserted that the `send` stays untouched -- written when it
had to. Its receiver is an ivar assigned from a constructor in the same file, and the plain call
beside it *was* being renamed, so the expectation was that rwr should ship a `NoMethodError`. The
fixture is updated and its notes now say why, because a fixture written after the behaviour is
how a limitation becomes a specification.

**The computed case gets a `Dynamic` residue context.** `send("display_#{attr}")` names nothing
rwr can enumerate, so this is not an occurrence of the anchor -- it is a location where the
completeness claim does not hold, which is the same product as the rest of the report.

**Scoped to the class the rule is about, and that scoping is the whole feature.** A dispatcher
appears in nearly every class; a computed name in an unrelated one says nothing about this
rename. Measured on discourse: unscoped it was 115 entries of 955, twelve percent of the report;
scoped to the target class, its descendants and the modules mixed into it, three. A caveat that
buries the report is not a caveat.

*Reverses if:* the dispatcher list proves too narrow or too wide. It is a closed set, which is
the point -- guessing from an interpolation's prefix whether it could produce the anchor is the
kind of inference this tool refuses.

## D86 - A definition's owner is its receiver, not its lexical nesting
**Decided.**

Ruby decides which class a definition attaches to from the *receiver*; lexical nesting only
supplies a namespace. rwr read the owner off the nesting, which is wrong three separate ways, and
each way is silent -- the run completes, the count looks plausible, and the wrong methods moved.

| written | owner | rwr said |
|---|---|---|
| `class ::Bar` inside `module Foo` | `Bar` -- `::` resets to top level | `Foo::Bar` |
| `class << Foo` inside `class Bar` | `Foo`'s singleton | `Bar` |
| `def Foo.bar` inside `class Bar` | `Foo`'s singleton | `Bar` |

The middle row is the worst of the three: a rename of `Bar.bar` rewrote a method living on `Foo`,
at exit 0, and a rename of `Foo.bar` reported *no residue* for the definition it had missed -- a
report claiming a completeness it did not have.

A scope entry may now be **rooted**, meaning it discards everything outside it rather than nesting
under it. Rooted names, `class << Constant` and `def Constant.name` all push one. An owner rwr
cannot name -- `class << obj`, `def obj.name` -- pushes a name no Ruby constant can spell, so a
rule naming a real class matches nothing inside: under-matching, which is the safe direction,
rather than silently borrowing the enclosing class's name.

`class << self` is untouched and stays transparent, because `self` *is* the enclosing class.

**Residue files a definition under its owner too.** The occurrence scan recorded every occurrence
against the scope it was written in, which is right for a *reference* and wrong for a *definition*:
`def Foo.bar` was filed under the class containing it, so the rename that cared could not see it.

**`def Constant.name` is now rewritten** (was reported). It was not a limitation of the matcher but
a shape the rename never emitted: the class-method expansion covered `def self.name` and a `def
name` inside `class << self`, and not the third spelling. It needs no scope, because the receiver
written in the source is what pins the class and nothing else can -- the definition most often sits
inside a *different* class, which is the whole reason it was missed.

**Kept, deliberately.** The constant in `class << Foo` is resolved lexically by Ruby and rwr takes
it as written, so a nested `Bar::Foo` under-matches. Closing that means resolving a constant
against the lexical nesting chain, and a wrong answer there converts a safe under-match into a
wrong rewrite -- the trade principle 2 refuses. Revisit if Prism exposes a resolved owner, or if
rwr grows constant resolution for its own sake; not before.

**Found by** reading Shopify rubydex's `docs/ruby-behaviors.md` and testing rwr against the
behaviours it catalogues. The testbed had `class << self` and nothing else in the family, so the
engine's blind spot and the testbed's were the same blind spot -- now `testbed/lib/account_owners.rb`.

## D87 - `extend self` and `module_function` collapse the two method tables
**Decided.**

A module that extends itself puts one method on both tables: `Util.foo` and `Util#foo` name the
same method. rwr treated `kind:` as decisive there, so a rename did half its job -- rewriting the
definition and filing every call as residue, or the reverse -- and the report looked complete
either way, because the half it missed was reported rather than dropped.

`Hierarchy` now records self-extending modules, and for those the kind check and the
`scope: singleton:` check both stop discriminating. `extend Other` is untouched: an ordinary mixin
does not collapse the extending module's own tables.

`module_function :foo` names particular methods and this does not track which -- it marks the
module. That over-admits *within one module* and never reaches outside it, and the alternative
under-reports: a missed call site is a NoMethodError, where an extra candidate is a call that still
resolves.

**The pre-filter was the real bug, and it hid the feature working.** The hierarchy admits a file
only if it contains `class` and `<`, or a mixin keyword. A module using `module_function` has none
of those, so the file was dropped before parsing and the module was never recorded -- the collector
was correct and never ran. `extend self` worked throughout because `extend` is a mixin keyword.
The pre-filter and the collector now read from one list, since a pre-filter naming less than its
collector is a silent under-report by construction.

This is the second time this pre-filter has done it. The comment above it already records the
first, and notes that the testbed scored the case anyway because a prose comment happened to
contain the words `class` and `<`.

**Also closed:** bare `attr` was missing from `DEFINERS`, so an unrelated class's own attribute
read as a reach where the `attr_reader` beside it did not. Every symbol `attr` takes names a method
on the enclosing class; its optional second argument decides whether a writer comes too and is
never a name.

**Not a gap:** constant multi-assignment. `FOO, BAR = [1], [2]` is a `MultiWriteNode`, so a rule
matching `$C = [...]` does not match it -- under-matching, which is the safe direction.

## D88 - A pattern's receiver is compared for presence, not just position
**Decided.**

`generated::children` returns the children a node actually has, so an absent optional field leaves
no gap. For a call that means `receiver` and `arguments` are both "the first child" when the other
is missing, and comparing children positionally lined them up: `$X.foo` matched `foo(bar)`, binding
`$X` to an `ArgumentsNode`. `bar.foo` is a `CALL` and `foo(bar)` an `FCALL` -- different programs,
reported as the same site. A block collided the same way, so `$X.foo` also matched `foo { 1 }`.

Receiver presence is now compared before the positional walk. **Receiver only**: a sequence
metavariable must be able to absorb nothing, so `foo(*$REST)` matches `foo()` where the pattern
carries an arguments node and the target does not, and comparing argument presence would break the
thing splats exist for. Once the receiver is pinned, nothing else can be the lone child in its
place.

**Why it survived.** Every pack rule using `$R.method` carries either more structure
(`$R.where($C).count > 0`) or a `type:` constraint, and a constraint cannot resolve an argument
list -- so renames declined these sites rather than rewriting them. The exposure was `rwr find` and
any hand-written rule with a bare `$R.method`. Find is observation, where over-reporting is as much
a lie as a miss.

**Found while** asking whether a rewrite should be validated beyond reparsing. It should, and the
question was worth asking: this bug was invisible to `verify`, which only checks that the file
still parses.

## D89 - The result is checked against the template, not only against the parser
**Decided.**

`verify` reparses the rewritten source and discards the whole transformation if it no longer
parses. That is the backstop for range arithmetic and it has a stated limit -- it cannot catch a
mistake that happens to stay valid. D-era evidence: `!$X.empty?` -> `$X.any?` wrote `any?xs`, which
Ruby reads as `any?(xs)`. Valid, wrong, and silent.

Each rewritten site is now re-matched against the template it came from. The question is the
obvious one to ask afterwards and nothing was asking it: *is what we wrote what we said we would
write?*

**Skipping is not failing.** Refusing a correct rewrite breaks a working run; missing an incorrect
one leaves things as they were before this existed, so every uncertainty resolves toward letting
the rewrite through. Skipped: an empty template (a deletion has no shape), a template carrying a
sequence transform (`*$ITEMS.sort` is an instruction, not output), a template that is not a single
expression, and any site whose node cannot be located again in the rewritten tree.

**Shape first, then bindings.** The shape check alone catches a mangled result and misses a correct
shape wrapped around the wrong code: `foo($A, $B)` emitted with its arguments swapped matches its
own template perfectly. Since a capture is spliced verbatim, a metavariable the template carries
over from the pattern must hold byte-identical text afterwards, and `plan` already holds each
match's environment -- so the second half cost recording what the captures were, not new machinery.

A capture the template drops is not compared, because there is nothing to compare it against, and
one that cannot be rendered contiguously -- a heredoc -- is absent rather than compared wrongly.

**Nested rewrites are the case that made this dangerous.** A rule can match inside its own capture:
`$R.freeze` over `x.freeze.freeze` matches twice, the outer capturing `x.freeze` and the inner
rewriting exactly that text. Comparing across it refused a correct rewrite at exit 5 -- the worst
failure a checker has, because it breaks work that was fine. Captures now carry their span, and a
comparison is skipped when *another site* sits inside it. A site's own edits never land inside its
own captures, since a capture is spliced verbatim, so a corrupted splice is still caught.

Recorded as much for the shape of the reasoning as the fix: a verification layer's own failure mode
is refusing correct work, and it needs the same evidence standard as the thing it checks.

**And the suite could not supply it.** Every property test asserted the run had not *errored* --
exit 2 -- where a refusal is exit 5, discards everything, and leaves the files byte-identical. An
assertion that the files match the original therefore passes on a total refusal. Three tests were
blind that way, so the suite could not distinguish "did nothing because there was nothing to do"
from "did nothing because it gave up".

The identity property cannot help here either, however good it is at splices: an identity rewrite
emits zero edits, so no site is ever checked. Only a rewrite that moves something reaches the
result checks, and only real code holds the shapes that break them -- `Date.today.freeze.freeze`
appears in rails, and nothing in the pack, the testbed or the fixtures matches inside its own
capture.

So the properties now assert on refusal (and on the per-file message, since a many-file run can
refuse some and exit differently -- which the round-trip test read straight through), and one runs
changing rewrites over the corpus. Verified by removing the guard and watching it fail, before it
was written to pass.

**Both checks are in memory, before the write.** `apply` -> `verify` -> `verify_template` all run
on a `String`, and `cli` writes only once the outcome comes back clean. There has never been a
partially-written file to undo, and there should not be one.

**Cost.** One extra parse of the rewritten source per rule application -- the same source `verify`
already parses, so the marginal cost is the match, which is bounded by the number of changed sites.

## D90 - A symbol naming the renamed method is rewritten where scope settles it
**Decided.**

D85 settled this for `send`: a literal name is not dynamic dispatch, and the only open question is
which class receives it -- which receiver narrowing answers. The same argument covers a macro
handed a symbol, with lexical scope in place of receiver narrowing: `attr_accessor :display_name`
inside `Account` names Account's own method and nothing else can be meant.

Rewritten now: the `attr` family, `private`/`public`/`protected`, `module_function`,
`private_class_method`/`public_class_method` for a class-method rename, `define_method`, and both
positions of `alias_method`. These were the largest family of sites a rename left broken.

**The allowlist is the safety argument**, at the bar `DEFINERS` already sets: every symbol the macro
takes must land on the enclosing class. `delegate :display_name, to: :account` forwards to another
class, and no amount of scope says which -- it stays residue, with `validates` and the callbacks,
whose two-hop spelling in a serializer a symbol cannot distinguish from the local one.

`*$BEFORE` and `*$AFTER` are what keep a multi-symbol macro intact: only the one symbol is spliced,
so siblings and layout survive.

**Two fixtures had recorded the limitation as the specification**, which is the same failure D85
recorded once already and is now on its second occurrence in the same corpus entry. The e2e residue
test used `attr_reader` as its example of a blind spot, and `006-metaprogramming-residue` expected
it unchanged. Both failed loudly, which is the job -- but the pattern is worth naming: a fixture
written to pin *current* behaviour becomes a specification for a limitation the moment the
limitation is worth removing, and it will always look like a regression first.

## D91 - A constant alias is the same class, and the hierarchy has to see it
**Decided.**

`Alias = Account` is not inheritance and not a mixin: it is one class reached by a second name. So
every question about the alias is a question about the class -- descent, method tables, a `type:`
constraint -- and a rename that stopped at the spelling left `Alias.new.foo` behind as a
`NoMethodError`.

`Hierarchy::canonical` follows the chain, with a bound rather than a visited set: `A = B; B = A` is
degenerate Ruby and the requirement is only that it stop. Both sides are canonicalised, so a rule
naming either spelling reaches code written with the other.

**Only a bare constant is an alias.** `LIMIT = 5` names no class; `Klass = Class.new` names one rwr
cannot follow and would have to guess at. Absent beats guessed, as everywhere else.

**The pre-filter had to widen, and this is the second time it has been the real bug.** The hierarchy
reads a file only if it looks structural -- `class` and `<`, or a mixin keyword -- and a constant
alias has none of those, exactly as `module_function` had none (D87). A file naming one of the
classes the rules are about is now a candidate whatever its shape.

Measured before and after rather than argued: static analysis said 23 rails files hold a constant
alias and 2 are invisible to the structural tests; the hierarchy's parse count went from 58 to 60
of 3,321. The roots are specific class names, which is what keeps this selective -- the predicate
is the one the per-round filter already applied, moved earlier.

**Not covered.** `Alias.display_name` where the rename is for an *instance* method stays residue,
which is correct: `Account.display_name` would get the same treatment, and the class method does not
exist either way.

## D92 - The hierarchy has no pre-filter, because it never paid for itself
**Decided.** Reverses the pre-filter half of D87 and D91.

A file was a candidate for the hierarchy only if it held `class` and `<`, or one of a list of mixin
keywords. That list restated what the collector looks for, and a restatement drifts from its
original every time the original grows: `module_function` (D87) and constant assignment (D91) were
both added to the collector and not to the filter, and both times the file was dropped before
parsing, so the collector was correct and never ran. A filtered-out file looks exactly like a file
with nothing in it, which is why both were silent.

The obvious fix was to make the filter *derive* from the collector. Measuring first said not to
bother, and said something better:

| | parsed | hierarchy |
|---|---|---|
| with the filter | 60 of 3,321 | 56.5ms |
| without it | 60 of 3,321 | 41.8ms |

**It saved no parses at all.** The per-round search already requires a file to name a class known to
be in the tree, and that is what keeps the count at 60; the pre-filter only decided which files got
*scanned* in later rounds. Running it over every file cost more than those scans -- minimum of seven
runs, on the same corpus, same binary otherwise.

**And it was hiding a third gap.** Candidates are chosen once, so a file relevant only in a later
round -- `Widget = Premium` where Premium is discovered in round two -- was excluded before its round
arrived. Every file being a candidate closes that by construction rather than by another keyword.

**Reversal.** If a corpus ever shows the per-round scan dominating, the answer is a better *index*
over names, not a filter that guesses which files are structural. The rule this cost three times: a
cheap test that restates an expensive one has to be derived from it or deleted, and deleting is
cheaper than deriving when it was not buying anything.

## D93 - A bare identifier below the pattern root names an object, not a call
**Decided.** Narrows D88's "compared for presence" to the receiver's *contents*.

Prism spells a bare lowercase name two ways depending on the scope around it: a `CallNode` with no
receiver when nothing declares the name, a `LocalVariableReadNode` when something does. Which one you
get is decided by the *caller's* declarations, not by the text.

A pattern is parsed on its own, with no surrounding scope, so it always gets the call spelling. The
matcher compared node kinds by discriminant, so `widget.status` matched only the undeclared spelling:

```ruby
def check;             widget.status; end   # CallNode receiver  -- matched
def check(widget:);    widget.status; end   # local read         -- missed
[1].each { |widget|    widget.status }      # local read         -- missed
```

Byte-identical source, matching or missing on whether the enclosing method happened to declare a
parameter of that name -- and missing *silently*, as a zero-result exit 1, which is the same answer
rwr gives for "no such code exists". Found during a repo-wide rename, where the failure is worse than
a missed grep: the sites that matched got rewritten and the sites that missed did not, so the sweep
left the codebase half-renamed and said it was done.

**The two spellings correspond below the pattern root, and only there.** Below the root a bare
identifier names an object, and both spellings name the same object; the pattern's `widget` and the
target's `widget` are the same receiver either way. At the root the identifier *is* the call, and
there the two spellings are different programs.

The distinction is not theoretical -- the testbed found it. Applied at the root as well, the
`Account#display_name` rename reached this, a `GT:ignore` site in `ArchivedAccount#to_s`:

```ruby
display_name = short_code if short_code
display_name || "archived"
```

That `display_name` is a local that shadows the method from the point Ruby parses the assignment. It
is not the method, renaming it is wrong, and the ground truth says so. Restricting the equivalence to
child position is what separates the two cases, and it needs no new parameter: `match_children` is
the only caller that sees a non-root pair.

**Not covered, deliberately.** A constant is not a local and an instance variable is not either, so
the equivalence reaches neither -- it is between two spellings of one identifier, not a licence to
conflate a name with anything else that reads like one. A metavariable placeholder is spelled as a
bare name too, and is excluded so `match_node` still binds it.

**Reversal.** If rwr ever grows a way to *spell* the difference -- a constraint meaning "the local"
or "the method" -- the widening should become the default rather than the only behaviour, and the
root restriction becomes the explicit form.

## D94 - Ruby's method notation is a designator wherever a rule is named
**Decided.** Extends D19's `method:`/`rename:` shorthand from the rule file to the argument.

`method: Account#display_name` is how a rule file names a method, and it carries the
instance-versus-class distinction Ruby itself carries. On the command line the same string meant
nothing -- `rwr check 'Account#display_name'` answered "no such file, directory, or built-in rule",
and `rwr find 'Account#display_name'` was worse: `#` opens a Ruby comment, so the pattern parsed as
the bare constant `Account` and reported every mention of it, exit 0, no diagnostic.

A notation that means something exact in a file and nothing at the prompt is a notation with a hole
in it. `load_all` now accepts `Konstant#name`, `Konstant.name` and `#name` wherever a rule is named.

**The reporting form is the renaming form with its templates dropped.** `rename:` became optional;
absent, `expand()` builds the same rule set and then clears every `rewrite:`, leaving findings. So
"where is this method" and "rename this method" are answered from *one* list. A second list is the
D92 mistake in a new place -- a cheap restatement of an expensive one -- and the way it would fail
here is the worst available: a search that under-reports where the rename over-reaches, so the
preview looks safe and the rename is not.

**Narrow on purpose.** Only the bare two-part form. `Account.display_name(1)`, `Account.new.foo` and
`$R.foo` are patterns and stay patterns, which matters because `.` is valid Ruby -- the notation
claims the two-part spelling and nothing else. `#name` names an instance method of no particular
class; with no class to resolve against, `kind:` is inert and it reaches explicit calls of either
kind, which is the right answer for a question asked without a class.

**`-r` renames through the notation.** `rwr rewrite 'Account#display_name' -r full_name` is the whole
rename with no YAML file -- definition, dispatchers, macros, implicit self. Without this the
designator would have been read-only for no reason: `-r` short-circuits `load_all` into a
pattern-and-template pair, which for a designator would rewrite the one call shape and leave every
other spelling behind.

**And `rewrite` with no new name refuses (exit 5).** It named a method but not a name to give it.
The version this replaced reported the method's sites and exited **0** having written nothing --
principle 1's failure in miniature, and the reason the refusal is a refusal rather than a warning.

**Residue means "neither rewritten nor shown to you".** Residue is reported against the rewritten
source, so a site a rule handled no longer carries the anchor. A finding rule rewrites nothing, so
that mechanism does not cover it and every site it reported came back a second time as unaccounted
for. Reported sites are now passed in as matched, and only when the run rewrote nothing -- otherwise
the recorded offsets are stale.

**Not covered.** `find` still reads its argument as a pattern, so the silent-comment case above is
only half fixed. Closing it means giving `find` the constraints, scope and hierarchy the designator
needs, which is `check`'s pipeline -- and routing it through `cmd_find` instead would reintroduce the
ERB blind spot, since only `cmd_apply` gives templates the structural-or-text treatment. That is its
own decision, with its own question about what `Account.display_name` should mean when it is also a
valid pattern.

## D95 - `find` takes a designator, through the same pipeline as `rewrite`
**Decided.** Completes D94; supersedes its "not covered" paragraph.

`rwr find 'Account#display_name'` was the worst spelling of the bug D94 half-fixed. `#` opens a Ruby
comment, so the pattern parsed as the bare constant `Account` and the command reported every mention
of it -- exit 0, no diagnostic, a confidently wrong answer to the single question the skill's own
routing description leads with ("find every place that calls X").

**One pipeline, three verbs.** A designator routes to `cmd_apply` in a new `Mode::Find`, not through
`cmd_find`'s pattern path. The verbs now differ only in what they do with the result and which way
their exit code points. That is the property worth having: if `find` and `rewrite` computed a
designator's sites separately, "preview, then apply" would stop being a guarantee, and the way it
would break is a preview that covered *less* than the apply. Pinned by a test that runs both and
compares the counts.

Routing through `cmd_find` instead was the obvious shortcut and would have been a real regression:
`cmd_find` discards templates, while `cmd_apply` gives them the structural-or-text treatment. A find
path built on it would have reintroduced the ERB blind spot for exactly the query -- "where is this
Rails method called" -- where views matter most.

**`.` is read as the method too, not only `#`.** `Account.display_name` is valid Ruby and previously
meant the literal call shape. Reading it as the class method is a widening: `$R.display_name`
narrowed to `Account` matches that same site, and adds the definition, the dispatchers and the
subclass receivers it was missing. The alternative -- `#` names a method, `.` names a shape -- was
rejected because it makes the *class-method* query a silent subset: no definition, no `send`, no
subclasses, exit 0, looking complete. That is D93's failure class again, and worse than the widening
it avoids. The literal shape stays reachable by writing `Account.display_name()`, which the notation
does not claim; a test pins that.

**The reading is announced, never assumed.** One stderr line in text mode and an `interpreted` object
in `-j`. D57's argument exactly: a result set that answers a different question from the one typed
reads identically to one that doesn't, unless it says so.

**Exit polarity is observation.** 0 when there are sites, 1 when there are none. Residue does not make
it 0 -- an occurrence rwr could not tie to this method is precisely *not* a site of it, and exiting 0
would answer "found" for a method that is not there. Reported either way.

**`find -j` now carries residue and suppressions.** It collected residue, printed it, and dropped it
from the document -- so the account of blind spots was text-only, which is principle 3's failure in
the plane where an agent acts. Suppressed sites are carried for a sharper reason: a suppression means
"do not act", and `find` does not act, so dropping one would remove a real call site from the answer.
Both fields are populated on the pattern path too.

**The boundary: `find` takes a designator or a pattern, never a rule file.** Once it took a file, it
and `check` would be one capability wearing two exit codes.

**A designator and a rename are validated, not trusted.** A `rename:` that is not a Ruby method name
built templates matching nothing, so the run reported every site as residue and exited 0 -- a typo
reading as "clean, nothing to do". That predates the designator by a long way; the CLI merely added a
second door to it, since `-d` arrives as an empty replacement and renamed the method to `""`. Both
are refused now, and deleting a method is refused outright: its definition and its call sites come
out separately, and removing one without the other is a `NoMethodError`. The general shape:
**an expansion that builds its own patterns has to check its inputs, because a malformed pattern does
not fail, it just fails to match** -- and a rule set that matches nothing is indistinguishable from a
codebase that is already clean.

**Known edge.** `#display_name` is Ruby's instance-method sigil, so its definition rules are
instance-only -- but with no class to resolve against, `kind:` has nothing to compare and its
explicit-call rules reach either kind. The announcement says so rather than claiming a narrowing that
did not happen, and `def self.display_name` shows up in residue rather than vanishing.

## D96 - A name mentioned inside a string is prose, and prose is reported
**Decided.** Extends D7's residue account; narrows nothing.

A rename moves code. The name it moves is also written in places a parser must *not* treat as code,
and those places cluster exactly where a public method documents itself: the doc comment above the
definition, the spec description, and the error message the method raises at its own caller. Reported
from a real rename of an RSpec matcher, where the defining file held **one** code occurrence and
**four** prose ones -- including `raise ArgumentError, "have_fetched reads a Router's #trace"`, which
after the rename named a method nobody could call. The better documented the method, the worse the
ratio, because a well-commented method is precisely the one whose stale prose reads as authoritative.

Comments were already covered. **Strings were not**, and the gap had a sharp edge: `Context::String`
fires only when the string's whole content *is* the name (`send("display_name")`), so a name inside a
sentence was invisible. `Context::Prose` covers that.

**They stay separate contexts, because the reader does different things with them.** A string that is
the name may be a live dispatch and will *break*; a name inside one is documentation and will go
*stale*. Collapsing them would hide which of those you are looking at.

**Reported, never rewritten** -- D7's rule for comments, for D7's reason. Prose containing an
identifier may be naming it or may be using an ordinary word, and rwr cannot tell. Reporting is a
fact; rewriting would be a guess, and the request that prompted this asked for the reporting half
precisely because it is the half that is well defined.

**Only a standalone mention.** `t("accounts.display_name")` is an i18n key and `"admin/display_name"`
a path -- one segment of a qualified name, not prose naming a method. A dotted, slashed or colonned
neighbour excludes it, and a string whose *trimmed* content is the name is the name rather than prose
about it, so a heredoc body holding just the identifier is not a mention either.

**The testbed decided that boundary, against the first version of this.** Reporting every string
occurrence took false positives from 3 to 6, and the two it added were both marked `GT:ignore` there
-- the i18n key and the heredoc body. Ground truth written earlier says a string is not code and must
never be reported; a fresh user report says the opposite. Both are right about their own example, and
the qualifier rule is what separates them. Precision is back to the prior budget with the reported
case still caught.

**Scoped like a comment, not like a call.** A call is a reach wherever it lives; prose is kept only
inside the anchor class, its contributors and its descendants. Unscoped, renaming a name as ordinary
as `name` or `save` would report every string in the repository containing that word and discredit
the report. The wide net has a spelling already: the classless designator `#display_name` has no class
to scope by, so it reports prose everywhere.

**Amended: a regexp is a literal too.** `/display_name/` is not a `StringNode`, so nothing scanned it
and a rename left every pattern written against the old name behind without a word. It reports as
`Prose` under the same boundary rules, and on discourse a `User#name` rename yields two prose rows in
total, so the widening costs nothing measurable. What it still misses: a metacharacter that looks like
an identifier hides the name beside it, so `/\Adisplay_name\z/` reads as the word `Adisplay_name`.
Escape-aware boundaries are a regexp-syntax problem rather than a prose one and were not attempted.

## D97 - A `def` pattern anchors on the name it renames
**Decided.** A bug, recorded because of what it says about the shape of the report.

`residue::anchors` began `let Some(call) = pattern.as_call_node() else { return Vec::new() }`, so a
pattern whose root is a `DefNode` produced no anchors at all. But `defines_a_method` returns true for
a `DefNode`, so such a rule *claimed completeness* and then searched for nothing.

The output was `residue: []` -- an empty list, which the skill documents as "rwr moved a name and
found nothing left over". It meant "nothing was looked for". A hand-written
`def foo($A); $B; end` -> `def bar($A); $B; end` is the most obvious way to spell a rename, and it was
the one spelling that got no account of what it missed.

The designator path was unaffected, because it expands to call-shaped rules that do produce anchors --
which is why this survived: the flagship path was covered and the hand-written one was not.

`def $M($A); $B; end` still anchors on nothing, correctly: the name is a metavariable, so there is no
one name the rule is about.

**Amended: the macro definers anchor too.** D97 fixed one of four spellings. `defines_a_method` counts
every `DEFINERS` macro -- `attr_reader :display_name` moves the name exactly as `def` does -- and
`anchors` had no arm for them, so `attr_reader :display_name` -> `attr_reader :full_name` printed
`residue: []` with every caller broken and unmentioned. The shape rules below the `def` arm rejected
all three remaining spellings for ordinary reasons: `define_method(:x) { $B }` on the block,
`attr_reader :x` and `alias_method :$A, :x` on an argument that is a literal rather than a
metavariable. A definer's anchors are the names its literal symbol and string arguments spell; a
placeholder argument fixes no name, which is `def $M`'s answer again. Not reached: `enum status: {...}`,
whose names are hash keys, and `Account.class_eval { attr_reader :x }`, which is not a definer call.

## D98 - A macro belongs to the method table of the body it sits in
**Decided.** Fixes a wrong rewrite shipped by D90; narrows D90, changes nothing else.

`attr_accessor :display_name` in a class body defines `Account#display_name`. The same line inside
`class << self` defines `Account.display_name` -- a different method, with different callers. The
line is byte-identical; only the enclosing body distinguishes them.

D94 gave the *definition* rules an `in_singleton(false/true)` guard for exactly this reason. D90's
*macro* rules shipped in the same release without one, so `rwr check 'Account#display_name'
-r full_name` over a class whose `class << self` holds `attr_accessor`, `define_method` and
`private` for the same name reported **four** sites and rewrote all four. Three of them configure
the class method, and renaming them is a `NoMethodError` for every caller of `Account.display_name`.
Exit 0, no residue, nothing said.

**The allowlist and the body are one decision, not two.** D90 argued the allowlist decides *whose*
method a symbol configures -- "every symbol the macro takes must land on the enclosing class". That
is only half the question: which of the enclosing class's two method tables it lands on is the other
half, and it is settled by the same lexical fact. So the two travel together now: the attr and
visibility family reaches the instance table from the class body and the class table from
`class << self`, `define_method`/`alias_method` likewise, and `private_class_method` /
`public_class_method` -- the one pair that names a class method *from* the class body -- stays at
`singleton: false` for the class rename.

**The mirror mattered as much as the bug.** Before this, `define_method(:x)` inside `class << self`
was rewritten by *either* rename, and the singleton `attr_accessor` only by the wrong one. A class
rename now reaches the singleton body's macros, which it previously could not.

**Why the suite was green.** `the_hash_form_stays_out_of_the_singleton` asserted on `rules[0]`; the
unguarded rules were 5-9. And the identity/round-trip property test passes byte-for-byte on the
wrong output, because renaming the wrong method is perfectly reversible. An assertion that a wrong
behaviour also satisfies is worth nothing -- both tests now loop over every scoped rule, and the
e2e fixture asserts the site *count* each direction.

## D99 - The method notation refuses the methods it cannot rename
**Decided.** Closes a hole D94/D95 left open; defers operator support.

`is_method_name` accepts `[a-z_][a-zA-Z0-9_]*[?!]?`, so `==`, `[]`, `[]=`, `<=>` and `display_name=`
made the notation parser return "not a designator". The caller then took the only other reading
available -- a **pattern** -- and in a pattern `#` opens a comment, so `Account#==` is the bare
constant `Account`. `find 'Account#=='` returned byte-identical JSON to `find 'Account'`, exit 0,
without the `read ... as` line that would have given it away; on a real repo `find 'User#name='`
returned 120 lines, every mention of the constant. Measured: `def foo=` appears 202 times in rails,
110 in discourse, 25 in mastodon; operator definitions 183/38/6.

**The parser now has three answers, not two.** "Not the notation", "the notation" and "the notation,
naming a method rwr has no rule set for". Only the third is new, and it refuses by name. Collapsing
it into the first is what made the failure silent -- the caller cannot refuse what it was told is a
pattern.

**Where the line falls.** After a `#` the argument is a designator whatever follows, because `#`
opens a comment and `Konstant#<anything>` can never be a useful pattern. After a `.`, which is
ordinary Ruby, only Ruby's closed set of operator methods and the `name=` writer suffix count --
anything else stays a pattern, or `Account.new.display_name` would stop being one.

**Refusal, not support.** Operator and writer renames are a feature with their own design: `[]=` and
`+@` are not spelled like identifiers anywhere in a pattern, the macro allowlist has no entry for
them, and `-r '<=>'` has to be accepted as a *target* as well. None of that is needed to close the
hole, and the hole is the part that ships a wrong answer.

**It also removes a misdirection.** `rewrite 'User#name=' -r full_name` used to reach `verify` and
fail with "the rewritten source did not verify: unexpected constant path after `class`" -- a true
statement about a symptom three steps downstream. `check` answered with "no such file, directory, or
built-in rule" and a list of twenty built-in rule ids. Both now name the method.

## D100 - A class designator resolves against the classes the run can see
**Decided.** Fixes the split that predates D90-D97; every decision leaning on the hierarchy inherits it.

The matcher spelled a class by its **qualified** name -- `scope_name_of` records `Billing::Account`,
`enclosing_class` joins the nesting -- and the hierarchy spelled it by its **last segment**:
`constant_name` returned `Account` for a `ConstantPathNode` and `ClassNode::name` gives the last
segment too. `verdict()` then compared exact strings and `descends_from` looked up the short key, so
one half of the engine thought `Account` and `Billing::Account` were one class and the other thought
they were two. Introduced by `0c283ec`, which made scope names qualified and left the hierarchy
short-keyed.

Three silent answers came out of it, and they pull in **opposite** directions, which is why no local
patch fixes them:
  - a namespaced class was unreachable by its short name -- `find 'Account#display_name'` over
    `module Billing; class Account; def display_name` returned zero sites at exit 1, and the
    definition was not in the residue list either;
  - `subclasses: true` was inert for a namespaced superclass -- the override was neither rewritten
    nor reported, `residue: []`, exit 0;
  - two classes sharing a last segment were one -- a rename of the top-level `Account` reached
    `class Premium < Billing::Account`.

Measured: 84% of rails classes are namespaced (1,837/2,185), 44% of discourse, 48% of mastodon. The
common case, not an edge.

**The rule, in one sentence: an unqualified class name means the class of exactly that name if this
run can see one, and otherwise the single class whose qualified name ends with it -- and when
several do, it resolves to none of them.**

Everything follows from that. `Account` finds `Billing::Account` when that is the only Account
around, which is the ordinary case and the one that returned nothing. `Account` means the top-level
`Account` the moment the run can see one, so it stops reaching `Billing::Account` and its
descendants. `LogSubscriber` on rails, where nine namespaces declare one and no top level does, is
ambiguous and resolves to nothing -- rwr has no basis for choosing `ActiveSupport::LogSubscriber`
over `ActionView::LogSubscriber`, and choosing is the failure the product exists to prevent. Qualify
it and it works.

**The set it resolves against is every constant the run saw name a class, references included.**
`class Premium < Billing::Account` names a class whether or not the file declaring it was parsed;
dropping references would have made `Account` unable to reach `Premium` through it.

**Ruby's own lookup, for names written in source.** A superclass or mixin written `Account` inside
`module Billing` resolves innermost-outwards -- `Billing::Account` first, then `Account` -- so the
sibling in the namespace wins over the top-level namesake, as Ruby does it. Only the designator,
which has no lexical position, gets the widening above.

**Qualified means qualified** -- amended, because the first implementation did not check. `resolve`
widened *any* name whose last segment had exactly one candidate, so on a run that could not see
`Sales::Account` -- a path scope that excluded it, a file that failed to parse -- the designator
`Sales::Account#display_name` resolved to `Billing::Account` and rewrote the class the caller had
explicitly named around, at exit 0. The widening is what the rule sentence says it is: an escape for
a name that did not say which namespace it meant. A written namespace is the caller being explicit,
and it is the remedy this decision offers for ambiguity, which makes it the worst place to guess.
The unit tests fed `resolve` only unqualified names, so they asserted the documented rule while the
code implemented a wider one.

**The call side too** -- amended, and it was the larger half. `resolve_type` returned the bare last
segment for a `ConstantPathNode` receiver, and `same_class` short-circuits on `one == other`, so the
hierarchy never ran: `Billing::Account.new.display_name` and `Account.new.display_name` were one
call site. A rename of the top-level `Account` therefore rewrote *both* classes' calls and only one
class's definition -- `NoMethodError` at exit 0, with nothing in residue -- and an ambiguous short
name, which resolves to no class on the definition side, resolved to *every* class on the call side.
`resolve_type` now returns `qualified(node)`, the same spelling `scope_name_of` records, which is
this decision's "one spelling, not two" applied to the axis it was not applied to first.

This moves `type:` for hand-written rules: `type: Account` no longer matches `Billing::Account.foo`
unless the hierarchy resolves `Account` to it. That is a narrowing, it is loud (the site is residue),
and it makes `type:` agree with `inside:`, which has compared qualified names since this decision
shipped. A rule whose two halves disagree about which class a name means is the bug, not the cost.

Measured -- classes living under a last segment shared by two or more classes: rails 1,306/5,631
(23%), discourse 687/7,066 (10%), mastodon 505/2,076 (24%). Mastodon's worst shared segment is
`Account`, with 16.

**A receiver is read where it is written** -- amended. The lexical rule above reached superclasses
and mixins because each was written at a site that remembered it; a **bare constant receiver** was
returned as written. `Account.new.display_name` inside `module Billing` was the top-level `Account`:
rewritten by a rename of *that* class -- `NoMethodError`, exit 0, nothing in residue -- and filed as
*residue* by a rename of `Billing::Account`. One name meaning two classes in one run, which is the
split this decision exists to close. The same literal reading reached a receiver inferred from an
assignment (`a = Account.new; a.display_name`), because that goes through `resolve_type` too.

`resolve_type` now reads both constant shapes through `Hierarchy::written_at`, which is `resolve`
with the match's own enclosing class.

Measured incidence for this half is **zero**: 102 bare receivers on mastodon and 663 on rails resolve
to a namespaced class while a top-level namesake exists, and none of them is a shape rwr resolves
(`Name.klass_method`, `Name.new.instance_method`) where the namesake also defines the method. Fixed
because the inconsistency is the bug, not because a corpus demanded it -- a rule applied in some
places and not others is how this arrived, twice.

The matcher's own unit tests could not see it: `applied` ran against an empty `Hierarchy`, where
every name resolves to itself, so every question routed through it was a string comparison. It now
builds one from the test's own source, as it already did for signatures.

**And residue asks about class names, not scope segments** -- amended, the third site and the last of
them. `["App", "Helpers", "Numeric"]` names `App::Helpers::Numeric`; `scoped_to` asked the hierarchy
about `Numeric`, which is not a class name at all. That was right only while the segment had exactly
one candidate to widen to, and it stopped being right the moment the same module was *also* written
relatively somewhere in the run -- because the written spelling goes into the index beside the
declared one. `include App::Helpers::Numeric` reported the concern's `def` and the implicit-self
calls in its body; `include Helpers::Numeric`, one word shorter, reported neither, at the same exit
code with nothing on either stream. The absolute spelling was passing by accident, which is why no
test saw it: every fixture used one spelling.

`scoped_to` now asks about the qualified prefixes of the scope stack. A `class << self` body keeps
its marker there rather than a class name, because `self` is the class object and a bare call in it
is a singleton method -- the asymmetry FOLLOWUPS records, preserved deliberately rather than changed
under cover of this fix.

Measured: namespaced `include`/`prepend`/`extend` arguments needing lexical resolution -- 70 of 1,124
on rails (6.2%), 0 of 363 on mastodon; `ActionController::Base` alone loses four. Rails' own
`ActiveModel::Type::Helpers::Numeric` had its `def cast` -- an override on three numeric types -- and
the `cast(value)` call in its body reported nowhere, while `Helpers::Mutable`, included by full path
in the same tree, was reported.

**Still literal, and deliberately: the constant index.** `by_segment` holds constants as *written*,
so a relative `Helpers::Numeric` is indexed as a class of that literal name beside the declared
`App::Helpers::Numeric`. Two candidates under the segment, so the short designator `Numeric#cast`
resolves to neither: exit 1 and an empty report, for a class that is the only one of its name. This
is what the accident above was made of. Measured -- 136 phantom entries on rails cost 36 of 6,632
declared classes their own short name (0.5%); 60 phantoms cost 8 of 2,303 on mastodon (0.3%). Left
open because the failure is in the safe direction -- a name resolving to nothing, never to the wrong
class -- and the remedy *widens* what a short name reaches, which is the direction "Qualified means
qualified" had to walk back. It changes this decision's resolution set and wants its own measurement.

**One spelling, not two.** `hierarchy::constant_name` is now `matcher::qualified` re-exported rather
than a second implementation, and `links` names every class through the matcher's own
`scope_name_of` / `enclosing_class`. Two modules that spell a class differently are talking about
different classes, and that is the whole bug; a shared spelling makes it unrepresentable rather than
merely fixed.

**What this does not do.** An ambiguous short name resolves to nothing and rwr does not *say* so --
the `read ... as` line is printed before the hierarchy exists, so naming the candidates needs that
announcement moved or deferred. Today the run still produces a residue report naming every
occurrence it could not account for, where before it produced silence and exit 1. Refusing outright
(exit 5) is the better end state and needs the same plumbing.

**Cost.** The candidate search now looks for last segments, because a finder for `ActiveRecord::Base`
misses the file that declares it -- `class Base` inside `module ActiveRecord`. Worst case on rails,
`ActiveRecord::Base#save`: 3,215 of 3,321 files parsed, 138ms of a 442ms run, minimum of seven.
Requiring every segment of a known name narrows it to 2,441 files and is *slower* at 251ms, because
last segments collapse a subclass tree onto one finder. D92 already accepted a full rails parse at
this scale.

## D101 - A designator's call rules admit an argument list
**Decided.** Closes a hole D94 left open on the call side; the definition side had it closed already.

`MethodRename::expand` built the explicit-receiver rule as `$R.{name}`, the dispatcher rules as
`$R.$SEND(:{name})` and the implicit-self rule as a bare `{name}`. All three are the **no-argument**
shape, and a call carrying arguments is a different node, so every such call was reported as residue
rather than renamed. The definition rule took `(*$P)` deliberately (D97); the call rules never got
the same treatment, and nothing recorded the asymmetry -- not FOLLOWUPS, not the docs, not
open-questions.

It is loud -- residue, exit 1 -- which is why it survived: "residue" reads as a list of judgement
calls, and here it was the whole rename. For a method with a *required* argument, every call site
there is lands in it, and the run moves the definition anyway. Measured on discourse,
`Guardian#can_see?`: **1 site and 226 residue entries before, 101 sites across 25 files and 126
after.** Share of explicit-receiver calls carrying a parenthesised argument list: rails 30%,
discourse 26%, mastodon 24%.

**`(*$A)` matches a call that passes nothing, in both spellings.** Verified before relying on it:
Prism gives a call without arguments no `ArgumentsNode` at all, and `matcher::vanishes` already lets
the splat absorb the absent list. So one rule covers `w.label`, `w.label("y")` and `w.label "z"`;
two rules per spelling were not needed.

**The rewrite needed the other half.** Matching worked; the *diff* had no correspondence for an
argument list the target lacked, gave up, and re-rendered the call from the template -- so a
paren-less `w.label` came back as `w.caption()`, a formatting change rwr does not own (minimal
diffs). `matcher::lone_splat_placeholder` is the argument-list twin of `lone_rest_placeholder`, and
`rewrite::align` carries the list across untouched, advancing the target cursor by one child when
the call has arguments and none when it does not. This is the same fix `def foo(*$P)` already had,
one node kind along -- which is the tell that the asymmetry was an oversight rather than a judgement.

**Cost: none measurable.** `*$A` contributes no literal, so the prefilter admits exactly the same
files -- 95 of 11,022 for `Guardian#can_see?`, 797 for `Topic#title`, unchanged either way. Wall
time on discourse, median of three: 1,720ms before, 1,525ms after.

**Still not reached, and still residue:** a call carrying a **block** (`w.label { ... }`,
`w.label("y") { ... }`), a call passing a block argument (`w.label(&:to_s)`), and a *receiverless*
dispatcher (`send(:label)` inside the class). Each is a different node shape rather than a different
argument list, so each needs its own rule; left open deliberately rather than bundled in here.

## D102 - `same_name_as` relates a name to a read of it, never two literals
**Decided.** Fixes a wrong rewrite in the shipped safe pack; narrows one constraint, changes nothing else.

`style/hash-shorthand` turns `{name: name}` into `{name:}`, and the correspondence it needs is a
*symbol key* against a *variable read* -- the same name under two node kinds, which is why
`same_name_as` exists at all. `identifier_of` answered for a symbol as readily as for a read, so
`{a: :a}` satisfied the constraint and the rule rewrote it to `{a:}`.

That is a **different program**: `{a:}` calls a method `a`, where `{a: :a}` holds the symbol. With a
method of that name in scope it silently returns something else; without one it raises
`NoMethodError`. Either way the output parses, so `verify` and a `ruby -c` oracle both pass it -- it
took a human reading diffs. And it ships in `rwr rewrite all`, no flags, the set the docs present as
safe to run unattended.

**The rule, in one sentence: at least one side must be an expression that *reads* the identifier.**
Two literals naming the same text are equal literals, not a name correspondence, and
`same_name_as` is not the constraint for that -- `is:` and `length:` are. This leaves the only
shipped user intact and narrows nothing else: `same_name_as` has exactly one caller in `verdict`,
and `identifier_of`'s other caller (`agree`, for `contains:`) is untouched, because sequence
correspondence is a different question.

Measured, `check style/hash-shorthand` sites before and after: discourse 1,781 -> 1,765, rails
141 -> 130, mastodon 107 -> 106. Twenty-eight wrong rewrites across three repos, every one of them
silent.

**Why the suite was green.** The rule's own fixtures had `{name: name}` and `{name: other}` -- the
match and the plain non-match. Neither is the case where two captures agree on *text* and disagree
on *meaning*, which is the only case the constraint can get wrong. Both spellings are fixtures now.

## D103 - A singleton receiver is parenthesised when the class is namespaced
**Decided.** Fixes an exit-3 refusal D99 was meant to have removed; the other half of D100's remedy.

`expand`'s third definition spelling is `def {class}.{name}(*$P)`, which reaches a class method
defined from outside its own body. For a constant path that is `def Foo::Bar.connection`, and **Ruby
rejects it**: the singleton receiver in `def` is a variable reference, and a path has to be written
`def (Foo::Bar).connection`. So `find`, `check` and `rewrite` all died at exit 3 with "pattern is not
valid Ruby: expected a delimiter to close the parameters" -- a true statement about an
interpretation rwr had already rejected, printed *after* announcing the correct reading. That is
exactly the misdirection D99 removed for operators, arriving in a new place.

**It pairs with D100's amendment, and the pair is the point.** This decision's remedy for an
ambiguous short class name is "qualify it and it works". For an instance method the qualified form
silently retargeted to a sibling namespace; for a class method it refused to run at all. Both halves
of the naming story were broken, in opposite directions, and a caller following the documentation
hit one or the other. Measured: 84% of rails classes are namespaced, and rails has 1,039
`def self.x` definitions across 468 files.

**The rule is kept rather than dropped.** The parenthesised spelling occurs **zero** times across
rails, discourse and mastodon -- as does the unqualified `def Konstant.method` in mastodon, with 4
each in rails and discourse -- so this rule is rare either way. It is still the only pattern that
names the class outright in a definition, and dropping it for namespaced classes would have traded a
crash for a silent gap, which is the wrong direction. Fixing the spelling costs one rule that
usually does not fire; the prefilter admits files on the method name, which is required anyway.

**The test is the property, not the case.** `every_pattern_the_notation_builds_is_ruby` prepares and
parses every pattern and template the notation produces, for a bare class, a namespaced class and
both notations -- because the bug was not "this index is wrong" but "a spelling nobody parsed".

## D104 - A named line past the end of its file is refused
**Decided.** `rwr find 'def $M; $B; end' x.rb:999` on a five-line file scoped the run to nothing,
matched nothing and exited 1 -- a clean "no match", indistinguishable from a real one and from a
typo'd line number in a CI script. Every neighbouring malformed range already refuses and says why
(`x.rb:0` -> "line numbers start at 1", `x.rb:9-3` -> "line range ends before it starts"); this was
the one that hid, and it is the same vacuous pass that made a nonexistent path an error.

The check reads the file it names and counts its lines, counting a final line with no trailing
newline. A file rwr cannot read is left alone: the walk reports it as a blind spot, and inventing a
range error there would name the wrong problem.

## D105 - A scope decides on the bytes a rule writes, not the span it matched
**Decided.** Extends D15 from conflicts to scoping. Fixes a defect that defeated the documented
CI story by construction.

`Changed::touches` was handed `effective_range(&m.node)` -- the **matched** span. For a rename the
matched node is the whole `def ... end`, so an edit anywhere in a body pulled the signature into
scope: a fifteen-line method whose only change was `j = 10` -> `j = 99` on line 12 had its line-2
signature rewritten, reported honestly as "rewrote 1 site(s)", and the rewritten line never appeared
in the diff that authorised it. `widget.rb:3-3` reproduced it identically, so this was not a hunk
parsing bug. The promise in `getting-started.md` -- "a rule with two thousand pre-existing sites
does not fail a pull request that added three" -- does not survive a rule that reaches ten lines out
of the region it was given.

**D15 already answered this question for a different purpose.** Its conflict unit is the edit range
rather than the match range, because edits are minimal and two nested matches usually write disjoint
bytes. Scoping asks the same question -- *which span is the one that counts?* -- and was answering it
the other way. `accountable_span` now plans the site and takes the union of its edits.

**It is the unit that was wrong, not the overlap test.** `touches` stays overlap rather than
containment, and `diff.rs`'s comment defending that stays correct. You cannot rewrite half an
expression: `things` / `.select { |t| ... }` / `.first` named on its `.select` line writes its
`.first` line too, and that is still the change's site. Under edit-range scoping it stays in scope,
because the edit overlaps the named line. The receiver on the first line is *not* written, because
the diff is minimal -- so a change confined to that line does not claim the site, which is the same
rule read from the other end.

**Where there is no rewrite, the unit is what the rule reports.** A finding rule and a bare `find`
pattern write nothing; what they are accountable for is the span they *publish*, which is exactly
the `byte_start`/`byte_end` of the finding. So they keep match-span scoping -- and the two answers
agree rather than diverging, because in both cases the unit is the bytes rwr claims. The difference
is visible and defensible: a finding about a whole method is about its body too, so editing the body
makes it yours; a rename claims only the signature, and writes only the signature.

**A refusal keeps the site.** When the plan cannot be computed -- a partial deletion, a
discontiguous capture -- there is no edit range, so `accountable_span` falls back to the matched
span, which is the superset the old behaviour used. The run's own plan then reports the refusal.
Dropping the site instead would convert a refusal into silence, which principle 2 forbids.

**Cost.** The probe plans one site at a time, so a scoped run pays one extra template parse per
candidate site in a file the scope already admits; unscoped runs do not pay it at all. Measured on
a 2,476-line discourse model with thirteen sites, a scoped run is not slower than the unscoped one
it is compared against -- the probe sits below the noise floor of process start and hierarchy
build, and the sites it filters out skip the real plan entirely.

**A template is scoped the same way.** `--diff`/`--since` narrowed the walk's `.rb` files and
left its templates whole, so `rewrite all --since main` rewrote every `.erb` site in the tree. A
template is now in scope when the change touched it, and a site in it when its edit, mapped back
through the fragment map, lands on a changed template line; a write past those lines is in
`wrote_beyond_scope` in template lines (D106). A span that does not map crosses two tags, which the
splice refuses, so it is kept and the refusal heard.

*Reverses if:* a rewrite is ever computed as a structural diff with no single byte range per site,
in which case the unit becomes the set of ranges rather than their union.

## D106 - A write past the scope is disclosed; residue is never scoped
**Decided.** The two halves of "what does a scoped run still owe you".

**A site is rewritten whole or not at all**, so a scope named on one of its lines gets the others
written too. That is correct and it is not silent: `wrote_beyond_scope` lists each such site in
`-j` and an unconditional stderr paragraph lists them in text. (It also carried a count on the
SARIF run, until D107 removed that output.) Unconditional for the reason the suppression audit is -- a scope is a promise about which
lines may be touched, and a run that breaks it legitimately still has to say so. It is not an `-e`
detail: `-e` answers "why was this candidate declined", and this is the opposite question.

`holds` is containment where `touches` is overlap; the two answer different questions and both are
derived from the same ranges, so neither can drift from the other.

The field is additive and absent when nothing widened, so `REPORT_SCHEMA` stays at 6 and a consumer
that has never seen it reads the document it always did. `find` needs no such field: under D105 it
scopes on the span it reports, so by construction it cannot widen.

**Residue stays unscoped, and the docs now say so.** Residue is the account of what rwr could not
tie to the rule: dynamic dispatch, prose, a template it could not parse. Those occurrences have no
reliable relationship to the lines a change touched -- the `public_send` that defeats a rename
usually lives in a file the change never opened -- so a scoped residue list would answer "of the
things I could not see, here are the ones near your change", which is not a claim worth making.
Scoping it would also make a blind spot disappear from a scoped run, which principle 3 forbids
outright.

It costs nothing in the gate it might have threatened: **residue does not move the exit code.** A
scoped run's sites are scoped, its exit code follows the sites, and the residue beside them is
information about the whole file. A reader will assume otherwise, so `getting-started.md` and
`github-actions.md` now say it in a sentence each.

*Reverses if:* residue ever gains receiver resolution good enough that an entry's location means
something about the rule's sites, at which point "near the change" becomes a claim rwr can make.

## D107 - SARIF comes out; `-j` is the only structured output
**Decided.** `--sarif`, `Output::Sarif` and `src/cli/sarif.rs` are gone, with no deprecation
window -- nothing was consuming them, so there was nothing to break.

**A second output contract has to be kept in step with the first, by hand, forever.** Every field
`-j` gained had to be decided again for SARIF, and the two documents drifted within days of each
other twice. The cost is paid per change; the audience was zero.

It also shipped three unfixed defects, and the worst of them is the one this tool exists to refuse:
`rwr find '<pattern>' --sarif` wrote **zero bytes and exited 0**. A surface that silently produces
nothing is indistinguishable from a clean run, which is principle 3 inverted -- and fixing it would
have been work on a path nobody walked.

**The channel it was built for turned out to be the wrong one anyway.** SARIF was recorded in
DESIGN.md section 8 as the cheap path to pull-request annotations, and it was cheap. But every
upload is attributed to GitHub Advanced Security, which is not renameable and files a `return nil`
simplification as a security event; its annotations cannot carry a suggestion, so a rule that knows
the fix can only describe it; and the comments cannot be deleted, even by an admin.
`script/pr-suggest.sh` builds the review from `rwr check -j` instead, with an applicable
`suggestion` block where a rule has one. That is the path in use.

**Nothing the SARIF writer knew is lost.** It was a serializer over data `-j` already carries, and
it modelled rwr's own subject badly: residue, unread files and unparsed templates are not defects,
so they had to be demoted to `note` and to tool-execution notifications to avoid reading as
findings. `-j` names them as what they are. D106's widening notice keeps its stderr and `-j` halves
and loses only its SARIF note.

*Reverses if:* a consumer appears that reads SARIF and cannot read `-j` -- a Code Scanning
requirement someone actually has, rather than one rwr assumed. Even then the honest shape is a
converter over `rwr check -j`, outside the binary, so the second contract is not rwr's to keep in
sync.

## D108 - A scope decides before the suppression audit does
**Decided.** Extends D105 and D106 to the one report they had not reached.

The suppression `retain` ran before the scope `retain`, so a `--diff` run counted acceptances
from lines the diff never carried. `rwr check all --diff` on a file whose only change was line 6
reported "1 finding(s) accepted by rwr:ignore directive(s)" for a directive on line 2 -- the
acceptance count was the whole file's rather than the change's, and that count is the one number
in the report a reviewer is meant to act on. The same held for an explicit `file:line` scope.

**Out of scope is out of the audit, in both directions.** A site the run was never going to
report cannot be *accepted* -- nothing was silenced, because nothing was going to be said. Nor is
its directive *stale*: the finding it accepts is still there, just not this run's to see. Calling
it stale would have printed "delete the comment" about a live suppression, which is a worse lie
than the count it replaced. So a covered-but-unscoped site marks its directive used and is
reported nowhere.

This is what the whole-file case already did. A `--diff` run drops untouched *files* before
parsing, so a directive in one was already neither counted nor called stale; a directive on an
untouched *line* of a touched file now answers the same way. The two were the same question
getting different answers because they were decided in different places.

**One pass, not two.** The scope test and the directive test now run in the same loop over the
hits, because the order between them is the whole point and two passes leave it free to be
reordered by accident. The site's accountable lines are planned once and serve both the scope
decision and D106's widening notice, so those cannot disagree either.

**Consequence: the local-collision guard now sees the scoped set.** It ran between the two
retains, so it used to refuse a whole file for a collision at a site the run was not going to
touch. Narrower, and in the right direction.

*Reverses if:* a caller wants a scoped run's audit to cover the whole file deliberately -- a
"what is this file's total suppression debt" question, which is a different question and wants
its own command rather than a scoped run that quietly answers it.

## D109 - Overlapping path arguments name one tree
**Decided.**

`rwr rewrite all w.rb w.rb` reported "rewrote 1 site(s)" twice; `rwr check all z.rb .` counted
every file in the repo twice, the suppression audit included. `rwr check app/ app/models/` is the
same bug wearing a plausible shape, and it is the shape a script produces -- a CI job building a
path list from the directories a change touched hits it without anyone typing anything odd.

**Deduplicated, not refused.** Refusal is for ambiguity, and there is none: the union of two
overlapping path sets has exactly one answer, which is every file once. Refusing would break a
generated path list for a case whose correct behaviour is obvious.

**Pruned at the root, not deduplicated per file.** A root another root contains adds nothing, so
dropping it means the walker never visits the file twice -- no per-file `canonicalize` on a tree
of eleven thousand, and the fix sits at the cause. Roots are resolved before comparing, because
`z.rb` and `./z.rb` are one file spelled two ways, and compared as paths rather than strings, so
`app/modelsx` is not "inside" `app/models`. A root dropped by mistake is a tree nobody checked,
and a pruned root is indistinguishable from an empty one -- the silence this tool exists to
refuse -- so that comparison has its own test.

**Nothing is reported.** Pruning creates no blind spot: every file is still walked, once. A line
saying "I ignored `app/models` because `app` covers it" would print on every run of a perfectly
correct command.

*Reverses if:* a root ever means something other than "walk this" -- a per-root rule set or
severity, say -- at which point two overlapping roots would carry different instructions for the
same file and the answer becomes a refusal.

## D110 - A directive may not accept half a rename; the run refuses
**Decided.** Amends D72.

```
# account.rb
class Account
  # rwr:ignore Account#display_name
  def display_name; "x"; end
end
# use.rb
puts Account.new.display_name
```

`rwr rewrite 'Account#display_name' -r full_name .` rewrote `use.rb`, left the definition alone,
and **exited 0**. The result raises `NoMethodError`. The directive on the call site instead breaks
it the other way.

Three things make this the worst defect of the arc. It is a **half-applied edit**, which DESIGN.md
names ast-grep for by name and principle 2 forbids. It exited **0** while `check` on the same tree
exited 1, so the preview-then-apply CI shape rwr documents reported success on the apply -- and
D29 says `check` is the preview of `rewrite` and a preview that disagreed would be a lie. And it
was reached through the id `docs/suppressing.md` explicitly tells you to write.

**The run refuses whole, at exit 5, having written nothing.**

*Why not exit non-zero and say the rename is partial.* The tree is still broken; the exit code
only tells you so. Recovery is a manual revert rather than a round trip, and there is no code that
fits: 1 means "there is work to do", 4 means a rerun makes progress and a rerun does not -- the
directive is still there. Worse, `check` would have to report the same partial answer for D29 to
hold, so the preview would have to promise a broken tree rather than prevent one.

*Why not honour the directive across the whole rule.* One directive would then silently cancel a
repo-wide rename from a file nobody opened -- the blanket blind spot this decision already
refuses for a bare `# rwr:ignore`, and the non-local reach that ruled out `disable`/`enable`
blocks. It is not even statable: the directive's effect would depend on which paths the run
walked, so `rewrite ... app/models` and `rewrite ... .` would answer differently about the same
comment.

*Why refusal is the right shape.* Principle 1 is "refuse rather than guess", and the input here is
not ambiguous but **jointly unsatisfiable**: "rename this method everywhere" and "do not touch
this site" cannot both hold when the sites are one edit. A refusal costs a round trip; a partial
write costs a revert. And it is the only one of the three answers under which `check` and
`rewrite` give the same answer *and* that answer is true.

**The discriminator is that the run moves a definition**, derived from the same per-rule answer
residue uses for completeness -- because it is the same fact. A rule that rewrites without moving
a definition (`return nil` -> `return`) has independent sites, which is exactly what a directive
is for, and that path is untouched. `find` writes nothing, so nothing can be split: it still
honours directives and still counts them.

**Run-level, not per-file.** `ScanOutcome::Refused` declines one source and lets the others
through, which here would write the same broken tree with a louder message. The check sits before
the write loop, so nothing has been written when it fires.

**No installed base to break.** `rg 'rwr:ignore'` over rails, discourse and mastodon: zero
occurrences. There is no frequency argument for or against this, and nobody's workflow depends on
the exit-0 behaviour.

*Reverses if:* renames gain a way to be partial *and correct* -- an alias left behind at the old
name, say -- at which point accepting one site has a meaning that runs, and the answer becomes
that alias rather than a refusal.

## D111 - `effective_range` stops at the terminator, and the surround is measured by own span

**Decided.** Amends D14. Two rules, one root cause: the range a splice uses is not the range a
match covers, because a node containing a heredoc occupies *two* stretches of the file and
`effective_range` returns one.

1. **The union stops before the terminator's line break.** Prism's `closing_loc` for a heredoc
   is `EOS\n`, and that newline ends the line the replacement will sit on, not the heredoc.
2. **What surrounds a subtree is measured by the nodes' own `location`s**, never by their
   effective ranges.

*The reduction, with no rule involved:*

```sh
printf 'foo(<<~EOS)\n  body\nEOS\nbaz\n' > a.rb
rwr rewrite 'foo($X)' -r bar a.rb     # before: "barbaz"   after: "bar\nbaz"
```

Two statements fused into one and `baz` promoted to an argument of `bar` -- which parses, so
`verify` was silent, `ruby -c` was silent, and the run exited 0. `DiscontiguousCapture` did not
fire because it guards a capture being *re-spliced*; here the heredoc was only being deleted.
This is the D14 hazard occurring inside the mechanism built to prevent it, which is the reason
D14 says documenting is not enough.

*The second symptom, and why the newline alone was not the fix.* A rule whose `match:` continues
past the block to a trailing element left that element behind:

```ruby
a = <<~TXT.lines.select { |l| l.start_with?("-") }.size   # => 2
a = <<~TXT.lines.count  { |l| l.start_with?("-") }.size   # => 8
```

`unwrap_to_subtree` deletes what surrounds the aligned subtree, and it asked for that surround in
effective ranges. Both the outer node and the inner one end on the same terminator, so they
compared equal and the `.size` was never deleted -- an `Integer` where an Array was, exit 0, no
diagnostic. Own spans do not have that failure: the heredoc body sits past both ends and belongs
to neither. Confirmed on all four positions a heredoc takes here -- bare receiver, deeper in the
receiver, inside the block body, and `Model.where(x: <<~SQL).count > 0` -> `.exists? > 0`.

*Why the correct edit rather than a refusal.* Refusing was defensible and was on the table.
Deleting an argument is an ordinary thing to want, and the correct edit states in one sentence --
give back the line break; measure the surround by own span. A refusal states in no fewer, and
costs every heredoc-bearing site in exchange.

*Own spans need a guard, and it earns its place.* When the deleted surround is what *opens* the
heredoc (`xs.lines.join(<<~T)` -> `xs.lines`), snipping it by own span alone strands the body
further down the file as bare statements -- which parse. `heredoc_opens_within` declines to emit
that edit and lets the caller re-render the whole node instead, which either covers the heredoc
entire or refuses on the capture. Measured, not assumed: without it that shape regresses, and
`rewrite::tests::unwrapping_takes_a_heredoc_in_what_it_deletes` is the case that says so.

*Blast radius.* 263 `<<~NAME.method` sites across rails and mastodon, **zero** of them reaching an
affected rule. The shape is ordinary, the bug was general to the engine, and nothing in either
corpus was being mis-rewritten today. Latent, not live -- which is why this ships as a fix rather
than a retraction.

*Reverses if:* edits become a structural diff over the tree rather than byte ranges, at which
point a node that does not move is never spliced and "the span a node occupies" stops needing to
be contiguous at all.

## D112 - A rule that cannot state its precondition reports; it does not rewrite

**Decided.** `performance/reverse-each` becomes a finding. `each` returns its receiver, so
`xs.reverse.each {}` evaluates to the reversed copy and `xs.reverse_each {}` to the original.
They are interchangeable exactly where the value is discarded -- a fact about the *statement
around* the match, which `where:` has no predicate for and structurally cannot: rwr matches a
node, and void context is a property of its position. On a 13-case file the rule matched 7
sites and 4 of them were non-void -- assignment, `.first` chained onto the result, an implicit
return, and a call argument -- each silently flipping the value.

*Why not delete it.* Deletion was proposed on "zero sites in rails and mastodon, blast radius
nil". Re-measured: **nine sites on discourse**, every one of them void, and
`phase0-results.md` had already recorded five. The rule finds real code, and the reader can
answer its question in one look -- is the value assigned, chained, returned or passed?

*Why not `unsafe:`.* That flag is run-level. It says "I accept this hazard", and then rewrites
every site the run touched, including the ones a reader would have declined. The hazard here
is per-site and the reader is the only one who can see it, which is the case the docs give
report-only rules for: the right answer depends on something rwr cannot see.

*What it costs.* A finding cannot be applied, so the nine discourse sites stop being a
one-command change. That is the point: seven of thirteen matched and four of those seven were
wrong, so "one command" was never the offer.

*The receiver hypothesis is disproved, not deferred.* `reverse` exists on Array and String
only, and String has no `each`, so every receiver reaching this rule is already an Array.
There is no receiver hazard to guard.

*Reverses if:* a `where:` predicate can say "this expression's value is discarded", at which
point the rule is a rewrite again and the fixtures below it already say what it should do.


## D113 - `redundant-stub-return` matches an allowlist of chains, not a `contains:`

**Decided.** "A stub returns nil already" holds only when nothing earlier in the chain set an
implementation, and `contains: receive($M)` does not check that. Against rspec-mocks 3.13:

| chain | with `and_return(nil)` | after removal |
|---|---|---|
| `receive(:each).and_yield(1).and_return(nil)` | `nil` | the yielded block's value |
| `receive(:bar).and_return(1).and_return(nil)` | `nil` | `1` |
| `receive(:bar).and_raise(Err).and_return(nil)` | `nil` | **raises** |
| `receive(:bar) do 42 end.and_return(nil)` | `nil` | `42` |

`and_raise` is the worst: the `and_return(nil)` was *suppressing* the raise, so a "redundant"
removal converts a nil return into an exception.

The match is now `receive($M).and_return(nil)` and `receive($M).with(*$A).and_return(nil)`.

*Why an allowlist and not `name_not: [and_yield, and_raise, and_return]`.* A denylist restates
rspec-mocks' set of implementation-setting methods and will drift from it the next time that
gem grows one -- and it drifts *open*, rewriting the new spelling silently. This is the "cheap
check that restates an expensive one" this codebase already refuses. Spelling the safe chains
out fails closed: an unlisted chain is simply not matched.

*It also closes the fourth row by construction.* `receive(:bar) do 42 end` binds its block to
`to`, not to `receive`, so `contains:` found the bare `receive(:bar)` inside the whole
`allow(...).to ... end` and admitted it -- while the brace spelling of the same program was
correctly declined. A receiver that must *be* `receive($M)` never sees either.

*The cost is nil, measured.* The two chains cover **11 of 11** sites on mastodon and **24 of
24** on discourse -- every textual `and_return(nil)` in either repo. The hazardous chains do
not occur there, so the narrowing loses no coverage and closes all four rows.

*This reverses the reason `contains:` was chosen* -- reaching `with(1)` without spelling the
chain out. Two rules spell it out instead, which is the trade: enumeration that fails closed
over generality that fails open.

*Reverses if:* rspec-mocks' chain API becomes enumerable from the gem rather than from memory,
at which point a denylist derives from the original instead of restating it.


## D114 - `string-replacement` keeps its gate and loses its reason

**Decided.** The `unsafe:` note warned that `tr` gives `^` and `\` special meaning. It does --
but not at `length: 1`, where negation has no character to negate and a lone backslash has
nothing to escape. Every single-character pair over printable ASCII plus `\n`, `\t` and `\0`
agrees between `gsub` and `tr`: **zero divergent pairs**. Both characters now have fixtures.

The note names what is actually unpinned: the receiver. `tr` is a String method and nothing in
the rule pins `$R` to a String.

*Why the gate stays.* The measurement arguably ungates the rule entirely -- `be-empty`'s own
reasoning is that `unsafe:` must name a way the program behaves differently, and a receiver
that is not a String is exactly that. It is thin, though, and every rule in the pack has an
unconstrained receiver. Left gated and written down here rather than changed quietly.

*Reverses if:* `type:` on `$R` becomes cheap enough to require, which pins the receiver and
leaves the rule with no hazard to name at all.

## D117 - A rewrite that can be silently wrong becomes a lint or leaves the pack
**Decided.** Governs the shipped pack; does not change the engine.

*Amended by D153 (a rewrite whose caveat can be named ships under `unsafe:`, loud or silent):*
silence alone no longer makes a rewrite a lint. Precision and true positives still do.

A hardening pass put fixtures on the five ActiveRecord performance rules and found seven cases
where the rule changed what the program does. The interesting part was not the seven; it was that
**six of them cannot be excluded by any predicate the rule language has**, so "narrow the pattern"
was not on the table and each rule had to be decided on what it is worth.

The line drawn, and it is about *silence* rather than about being wrong:

- **Loud when wrong, and the caveat names it -> stays a rewrite.** `sum` turns
  `['a', 'b'].inject(:+)` into a `TypeError`. It is held back unless `--unsafe`, prints its reason
  beside the diff, and every other way it differs is either loud or more accurate (`sum`
  compensates float rounding; `inject` does not). The caveat now names all four.
- **Silent when wrong, but worth pointing at -> becomes a lint.** `pluck` cannot know that
  `Account.all.map(&:display_name)` reads an overridden attribute reader, so `pluck(:display_name)`
  returns different values with nothing raised. Measured, roughly a third of its sites name
  something that is not a column at all -- 211 of 656 matched symbols on rails, 88 of 278 on
  mastodon, both 32%. It reports and proposes nothing, and its caveat became the four conditions a
  human standing at the site can check.
- **Silent when wrong, and nothing to weigh against it -> deleted.** `relation-count` turns
  `Model.group(:kind).to_a.size` from an Integer into a Hash. Across two corpora it has no true
  positives: 0 sites in mastodon, 76 on rails, every one in ActiveRecord's own `test/` and every
  one an assertion where materialising is the point.

**What blocked the six.** Three gaps in the rule language, each found by trying:

- `where:` cannot constrain a metavariable that appears only inside a `contains:` sub-pattern; it
  is refused at load as one `match:` never captures. So `$X.$ASSOC.$FIELD` cannot say "and
  `$ASSOC` is not `id`", which is 26 of `possible-n-plus-one`'s 91 findings on mastodon.
- There is no negative containment. `orders.includes(:customer).each { |o| o.customer.name }` is
  visibly eager-loaded *inside the matched receiver*, and the rule cannot decline it.
- `name_not:` reads a **bare** identifier -- `bare_name` wants no receiver, no arguments and no
  block -- so it cannot see the method at the tail of a chain. `$R: { name_not: [group] }` does not
  exclude `Model.group(:kind)`, and `name_not: [includes]` does not exclude
  `orders.includes(:customer)`. Both present no name and pass.

The first two are one capability seen from two sides. Until it exists, a rule that needs it says
so in its own header and pins the false positive as a fixture, so the gap is visible where the
rule is read rather than only here.

*Reverses if:* the language gains those predicates. `relation-count` comes back as a rewrite the
moment `group` can be excluded, and `possible-n-plus-one` regains `find_each` -- left out because
it took mastodon from 91 findings to 133 and 35 of the 42 new ones carried a visible
`includes(...)`, taking that false-positive class from 4/91 to 39/133.

## D115 - A pattern's `.` matches `&.` only at the pattern root

**Reversed (D143).** The root exemption is gone; `.` and `&.` never match each other.

`style/inverse-any` rewrote `!xs&.any? { |i| i.ok? }` to `xs&.none? { |i| i.ok? }`. Verified on
Ruby 3.4.9: `!nil&.any? { |i| i.ok? }` is `true` and `nil&.none? { |i| i.ok? }` is `nil`. **A guard
flips, the output parses, and the `&.` sits exactly where the author said the receiver may be nil.**
The same mechanism turned `x = x&.+(1)` into `x += 1`, which raises where the original returned nil.

The cause is that `&.` is not an atom. Node equality is variant + atoms + children (D36), a
`CallNode`'s only atom is its name, and safe navigation is a flag -- so `.` and `&.` compared equal
everywhere.

**A pattern's `.` matches `&.` at the pattern root, and nowhere else. Below the root the two are
different operators and do not match. A rule that wants the nested case writes `&.` and gets it.**

*Why not stop preserving `&.` through the splice.* That is B8, and B8 is right: normalising `&.` to
`.` ships a `NoMethodError` on nil. The bug is not what the splice writes, it is what the match
accepted.

*Why not make `.` never match `&.`.* Renames are the product's main use and they reach call sites
through a pattern with a literal dot (`$R.name(*$A)`), so a blanket narrowing would drop every
safe-navigated call site of every rename. Measured on rails, renaming a method with 14 `&.` call
sites: 15 sites before, 15 after with the root exemption, and the `&.` preserved in each. A blanket
rule would have given 1. The loss would at least have been *loud* -- residue collects any call whose
name is an anchor and does not filter on safe navigation, so the dropped sites would be reported
rather than silently missed -- but a rename that hands back 14 sites for a human to finish is not a
rename.

*Why the root is the right line, and not a heuristic.* `&.` decides whether the rest of its
expression runs at all. **When the pattern root is the safe-navigated call, the match is exactly the
guarded expression**, and any rewrite substitutes one call for another inside that same guard: the
guard's scope is unchanged, so `nil&.display_name` and `nil&.full_name` are both nil. **When the
call is nested, the pattern has matched an expression that *consumes* the guarded value**, and the
rewrite is free to change what consuming it means -- which is precisely what negation, assignment
and a guard do. The matcher cannot check that, because the template is not visible from where the
match is made, so it refuses (principle 1) rather than guessing.

*Why not a `where:` predicate the rule opts into.* No predicate can be written: by the time a rule
could ask "was that an ordinary dot", the match has already been made and the finding already
exists. The opt-in also points the wrong way -- it asks every future rule author to remember a
hazard, and the ones who forget get the silent wrong rewrite. The root exemption defaults to safe
and costs the common case nothing.

**Zero corpus movement.** hash-shorthand, inverse-any and redundant-self-assign on rails and
mastodon: 130/106, 0/1 and 6/0 sites, byte-identical before and after. The shapes this refuses do
not occur in either corpus, which is the expected shape of the result -- it closes a correctness
hole without costing a single legitimate conversion.

*Reverses if:* the matcher gains sight of the rewrite template, at which point the honest question
becomes "does this template keep the guarded value in the same position", and the root is a proxy
for it rather than the rule itself.

## D116 - "A bare name" is Prism's `VARIABLE_CALL` flag, not our reading of the call

`same_name_as` treated `a()` as a read of `a`, so `style/hash-shorthand` rewrote `p({ a: a() })` to
`p({ a: })`. With `def a = 99` and a local `a = 1` both in scope those are different programs -- 99
against 1 -- and both parse.

The predicate had already been wrong once, in the same direction: it matched `{ a: :a }` until a
fix required one side to *read* the identifier. That fix was correct and incomplete, because
`bare_name` accepted a `CallNode` whenever it had no receiver, no arguments and no block -- **all
three of which `a()` satisfies. Its parens live in `opening_loc`, which the test never consulted**,
and explicit parens are precisely how Ruby says "the method, not the local".

**`bare_name` asks `call.is_variable_call()`.** Prism sets `VARIABLE_CALL` exactly when a call was
parsed from a bare identifier that could have been a local read, which is the question being asked.

*Why the flag rather than adding the parens check.* Because a third spelling would otherwise be
waiting. This is the first principle about a cheap check that restates an expensive one: the parser
already decides this, and re-deriving its answer from the fields that happen to be visible is how
the predicate went wrong twice. Asking the parser cannot drift from the parser.

**What the flag rules out, checked**: `a()`, `a(&blk)`, `a(*args)`, `self.a` and `a.()` are all
declined; `{ name: name }`, `{ :name => name }`, `{ Name: Name }` (a constant read, which must keep
matching) and both double-splat positions still convert. A local shadowed later in the scope needs
no special case -- Ruby resolves a bare `a` before its assignment as a method call, and the
shorthand resolves it the same way, so the two agree.

**Zero corpus movement**: hash-shorthand is 130 sites on rails and 106 on mastodon, before and
after. `{ a: a() }` is a shape nobody writes; it is a correctness hole rather than a frequency
problem, which is why fixtures rather than corpus counts are what pin it.

*Reverses if:* Prism's flag stops meaning "could have been a local read" -- pinned by
`an_empty_argument_list_is_not_a_variable_call`, which fails if it does.

## D118 - Every valid binding on a node is a match; the split point is a real choice

**Decided.** Supersedes the second half of Q13. `{ name: name, value: value, verified_at:
verified_at }` converted one pair, reported `rewrote 1 site(s)` and exited 0 -- so the caller had
no reason to run again, and the diff was a third of a conversion. That is the failure this codebase
names ast-grep and Synvert for, and it was ours.

**The cause was not the overlap test.** D15's conflict unit is already the edit range, and D105
already extended it to scoping; `plan` sorts by edit range, drops only what a wider edit contains,
and refuses on partial overlap. None of it ran, because the alternatives never existed: `walk`
pushed the first binding that satisfied the rule and `break`, so `find` reported one match on that
hash and `plan` was handed one. A diagnosis of "both matches overlap" would have relaxed a test
that was correct.

**A match is a node *and* a binding.** Where a flanking sequence metavariable makes the split point
a choice -- `{**$B, $K: $V, **$A}` over a three-pair hash -- each choice binds a different pair, and
they are three matches, not one reported thrice. D15 already says `find` is observation and
suppressing a nested match would be a lie; suppressing an alternative binding is the same lie one
axis over.

**Enumeration is not the auto-fixpoint D15 bans.** Q13 declined this citing `foo($A) ->
foo(bar($A))`, which matches its own output and diverges. That argument does not reach here:
bindings are enumerated against the original tree, the set is finite and computed once, and no
output is ever re-matched. Divergence needs re-matching output. The mechanism is the one Q13 built
for rejections -- a taken split is forbidden and the node re-matched -- and it terminates for the
same reason: a list has finitely many splits.

**The existing machinery then decides, and both of its answers are honest.** Minimal edits over
distinct pairs touch disjoint bytes of the shared parent, so D15 lets them all through. Where a
template diverges and each binding re-renders the whole node, the edits genuinely conflict: all but
the outermost are dropped, counted, and reported as `N further match(es) sat inside a rewritten
range; rerun to apply them` at exit 4. No new reporting was needed -- the counts were always
derived from the matches, and the matches were what was missing.

**A suggestion is per line, not per site.** Two pairs of one hash are two sites sharing one line,
and each `Site` rendered its own pair converted against an otherwise untouched line -- so applying
either GitHub suggestion reverted the other. `at` now groups by the lines an edit lands on, so
`at.len() <= sites` and each entry carries what that line actually becomes.

**Measured**, hash-shorthand, one pass: rails 130 -> 196 sites, mastodon 106 -> 146, leftover
41 and 28 -> zero. The baseline needed five passes on each corpus to converge, and its fixpoint is
byte-identical to the single pass -- so this converts nothing new, it stops hiding what it had
already found.

*Reverses if:* a pattern is found whose bindings are not finite, or whose enumeration is quadratic
on a shape that occurs -- at which point the cap becomes a budget and has to be reported when hit,
rather than the backstop it is.

## D119 - Children correspond by slot, not by index

**Decided.** `generated::children` compacts absent optional fields away, so equal arity is not
evidence that two child lists line up. A `CallNode` carries an optional receiver, argument list and
block: `$R.select { |$P| $B }.first($A)` and `$R.detect { |$P| $B }` are both two-child calls, one
holding an argument list where the other holds a block. `align` paired them by index.

**Both directions were wrong and only one was loud.** Unwrapping, the block's text was spliced into
the argument's span and `verify` refused with `unexpected '{', expecting '}' or a key in the hash
literal` -- a parse error about a hash, on source containing no hash, three steps from the cause and
exactly the misdirection D99 exists to remove. The other way round, `$R.map { |$P| $P.$M }` ->
`$R.pluck($M)` localized the template's argument list onto the target's block and wrote
`xs.pluck name`: valid Ruby, exit 0, and not the parenthesized call the template describes. A check
that only fires when the wrong splice happens not to parse is not a check.

**Corresponding slots hold corresponding kinds**, so `align` declines a pair whose pattern and
template nodes are different kinds and neither is a metavariable. The placeholder exemption is what
keeps this from rejecting every rule that rewrites one shape into another; the alignment then falls
through to `unwrap_to_subtree`, which finds the real correspondence. `.first($A)` now rewrites
rather than refusing, and the control without the argument is unchanged.

*Why not read the slots from Prism directly.* That is the better fix and it is a generator change:
`children()` would have to keep a slot tag, which `script/gen-compare.py` can emit and every caller
would then thread through. The kind check is derived from the same nodes rather than from a list of
node kinds maintained by hand, so it does not drift -- but it is a proxy, and it accepts a pair of
same-kind nodes in different slots, which no node in Prism currently offers.

*Reverses if:* `children()` learns to carry its slots, at which point the comparison is the slot
itself and the kind check is redundant.

## D120 - A per-file refusal may not split a rename either; the run refuses whole

**Decided.** Extends D110 to the other road to the same defect.

```
# z_def.rb
class Widget
  def tint(text, color, mode: nil); [text, color, mode]; end
end
# a_call.rb
w = Widget.new
w.tint('a', 'b')
Widget.new.tint('c', 'd')
```

`rwr rewrite 'Widget#tint' -r color .` refused `z_def.rb` -- correctly, the method's own parameter
really is named `color` -- and **wrote `a_call.rb` anyway**. Both call sites moved, the definition
kept its name, `NoMethodError`, at exit 5. Renaming rails `ActiveSupport::LogSubscriber#color` hit
it on a real corpus: one file refused, four written, 14 sites.

**The collision guard is right and the plumbing was wrong.** It returned `ScanOutcome::Refused`,
which is by name the per-file shape D110's own comment rejects: it "declines one file and lets the
rest through -- the same broken tree with a louder message". D110 put its directive check in front
of the write loop and left the older refusal path behind it, so the two answers to one question
disagreed. The check now sits beside D110's, before the write loop, and refuses the run whole.

**Same guard as D110's**, and for D110's reason rather than by imitation: `renames_a_definition()`.
A collision is reachable for a rule that moves no definition -- `performance/detect` introduces
`detect`, which may already be a local -- and there the sites are independent, so declining one file
leaves every other one correct. That path keeps the per-file refusal, and an e2e test pins it.

*Why not make the collision guard run-level inside the engine.* The engine scans one source at a
time and by construction cannot see the others; run-level is a property of the run, so it belongs
where the run is assembled. Putting it in the engine would also have needed a second answer to
"does this rule set move a definition", which is the cheap-check-that-restates-an-expensive-one
failure the first principles name.

*Reverses if:* renames gain a way to be partial and correct -- D110's condition, and the same
answer would follow here.

## D121 - A body metavariable matches a body Prism did not give the target

**Decided.**

A rename's definition rule is `def {name}(*$P); $B; end`. Prism gives `def label; end` a **nil
body**, so `$B` had nothing to bind and the pattern did not match. The call sites moved, the
definition did not, and the run exited **0** on a tree that raises `NoMethodError`. The parameter
list is irrelevant -- `def label(a); end` failed too, while `def label; 1; end` and `def label = 1`
were always fine. **The empty body is the whole trigger.**

**Absence and emptiness are different in Prism, and this is the third slot to need saying so.**
`vanishes` already let `foo(*$REST)` match `foo()` and `def foo(*$P)` match a `def` with no
parameter list, both because the pattern carries a child the target lacks. A body is the same
situation, so "any body" has to include none: a lone body placeholder binds the empty sequence.
`align` needs the matching half, or the diff overruns, gives up, and re-renders the whole `def`
from the template -- which is how the parameter-list twin once produced `def full_name()` with the
body reflowed.

**Measured, on rails and mastodon.** Definitions the rule reaches: rails 34,731 -> 35,134,
mastodon 8,641 -> 8,698. **Gained 403 and 57; lost zero** -- the new match set is a strict
superset, checked by location rather than by count. An identity rewrite of `def $M(*$P); $B; end`
over all 6,512 files is byte-identical, so the new path splices nothing. On 30 sampled
empty-bodied methods per corpus, definitions moved 0/30 -> 19/30 (rails) and 0/30 -> 14/30
(mastodon), every result still parsing; the remainder are the sampler's own misattributions
(nested namespaces, `class << self`, one-liners with a real body), not misses.

**It widens block bodies too, and that is the same rule rather than a side effect.** Every `$B` in
the shipped pack is a block body, so `select { |x| }`, `map { |x| }`, `any? { |x| }` and
`reverse.each { |x| }` now match. Each rewrite stays equivalent on an empty block --
`[select{}.first, detect{}, select{}.size, count{}, !any?{}, none?{}]` is
`[nil, nil, 0, 0, true, true]` -- and `possible-n-plus-one`, whose `$B` carries a `contains:`
constraint, correctly declines one, because an empty body contains nothing. All 131 rule fixtures
pass.

*Why not a second definition rule for the bodyless shape.* It would double the definition rules per
designator to spell one Prism fact, leave `contains:` and every hand-written rule still broken, and
put the fact in `rule.rs` where the next pattern to need it would not find it. The matcher is where
absence-versus-emptiness already lives.

*Reverses if:* Prism gives an empty body an empty `StatementsNode` instead of none, at which point
ordinary child matching handles it and all three `vanishes` arms go.

## D122 - A half-applied rename is reported and exits non-zero; it is not refused

**Decided.** The exception to D110, and the reason is which end rwr could see.

A rename that moved call sites and **no** definition has applied half of one edit. It was reported
as `definition` residue -- and exited **0**, so a script read success. Where the definition sits
outside the walked path there is no residue either, so it was **silent**: `rwr rewrite
'Widget#label' -r caption app` with the class in `lib/` rewrote the call, said nothing, exited 0,
`NoMethodError`.

**Not D110's refusal.** D110 refuses because the input is *jointly unsatisfiable* and rwr can see
both ends: it found the site, could rewrite it, and was told not to, so deleting the directive is a
real round trip. Here rwr **did not find the other end**, which is a blind spot -- and the first
principles' answer to a blind spot is to report it, with principle 2 adding "and set the exit code".

**Measured, because the difference is a population.** ~9% of rails methods have no `def` for the
definition rule to reach: **3,304 `attr_*`-defined methods on rails and 410 on mastodon**, plus
`define_method`, `delegate` (177 lines on rails) and ERB. Refusing those would veto the rename
permanently rather than cost a round trip -- there is nothing to delete, and no flag would help. It
would also assert that a definition does not exist on the strength of not having seen it.

**The trigger is what moved, not what was reported.** Definition residue is the wrong key: `def
self.label` beside `def label` is a *different method*, declining it is correct, and it is reported
as definition residue. Keyed on residue the guard fired 3 times on 120 real renames and **all three
were false alarms**. Keyed on "this rule group rewrote sites and none of them was a definition" it
fired **0 times on the same 120**, and it is sound by construction: sites were written, so if no
definition moved the new name has no definition anywhere rwr walked.

**Grouped by rule id**, because a designator expands to several rules that share one -- the
definition, the calls, the dispatchers. Per run instead, one group's call rule would vouch for
another group's definition. The per-rule `moves_definition` vector is kept rather than folded into
the `renames_a_definition` disjunction for exactly this.

**Exit 1.** Not 4, which promises a rerun makes progress; not 5, which promises nothing was written
and is what D120 relies on; not 2, since nothing went wrong. 1 already means "there is work to do",
which is true and is the answer `check` gives on the same tree. `rewrite` returning `Negative` at
all is new, and this is the only thing it returns it for.

**It fires on real code immediately, and on a defect it did not cause.** `Account#suspended?` on
mastodon rewrites 9 call sites and leaves the definition, because that definition lives in `module
Account::Suspensions` and the *matcher's* scope check does not consult `hierarchy.contributes_to`
the way residue's does. mastodon has 87 `ActiveSupport::Concern` modules and 241 methods under
`app/models/concerns`; rails has 208 concern modules. Every such rename has been half-applying at
exit 0. D122 surfaces it; closing it is a separate decision about scope resolution, and the numbers
above are the case for taking it.

*Reverses if:* the matcher learns to reach a definition wherever the hierarchy says the class got
it, *and* renames gain a way to be partial and correct -- at which point the remaining cases are
genuine refusals in D110's sense rather than blind spots.

## D123 - A rename moves a definition a mixin contributes, but only where the mixin is not shared

**Decided.** D122's "*Reverses if*" clause, taken: the matcher now reaches a definition wherever the
hierarchy says the class got it -- with one restriction, which is the whole of this decision.

**The defect was the two halves disagreeing.** `residue::scoped_to` consults
`hierarchy.contributes_to`; `matcher::verdict`'s `inside` check did not. So a rename of a
concern-defined method rewrote every call site, declined the definition, and *reported that very
definition* in the same run -- self-contradictory output over a tree that no longer ran. It is not
concern-specific: any `include`d module does it, and `ActiveSupport::Concern` has nothing to do with
the mechanism.

**`include`/`prepend`, never `extend`.** The mixin map lumps all four spellings together, which is
right for a report -- any of them could be where the method is written -- and wrong for a rewrite.
`extend M` puts M's `def foo` on the host's *singleton* table, so an instance rename that consulted
the undifferentiated map would move a class method's definition: a wrong rewrite from a node
identical to the one it wanted. `included` is kept alongside `mixins` the way `refines` already is.
Refinements stay out for their own reason (D78): they only apply where a file says `using`.

**Shared modules are declined, not renamed.** A module mixed into an unrelated class defines *that*
class's method too. Moving it is correct Ruby and a wider question than `Account#suspended?` asked --
and, worse, the sibling's call sites sit outside the receiver narrowing, so they would *not* move
with it. The rename would complete and exit 0, with the sibling's now-broken calls filed as ordinary
residue -- `rewrite` does not exit 1 on residue, so the only trace of a `NoMethodError` just shipped
is one line among the blind-spot noise. Declining leaves the
definition as residue and D122's non-zero exit, which is an account the caller can act on. So: move
the definition only when every class rwr saw mix the module in is the anchor or a descendant of it.

**The announcement is left alone, because the restriction is what keeps it true.** It reads "the
instance method `suspended?` on Account and its subclasses". Where the rename proceeds, that is
exactly the blast radius -- no other class has the method. Where it would be wider, rwr declines
rather than renaming, so there is no case in which the sentence understates what was done. Had the
shared case been renamed, the announcement would have had to name every includer, and this project's
rule is that a result set which silently answers a different question than the one typed is the
failure the notation exists to avoid.

**Measured, and the measurement changed the design twice.** On a 60-method sample of concern-defined
methods on mastodon's `app/`, the first cut turned 11 half-applied renames (exit 1) into complete
ones (exit 0) -- and 7 of the 11 were modules shared with 2 to 60 unrelated classes. The exclusivity
check was passing *vacuously*, for the reason D124 records. With that fixed, the same sample turns
**4** renames complete and declines the rest, with nothing that used to rewrite correctly stopping.
mastodon has 85 concern modules (46 with one includer, 34 shared, 5 unseen); rails has 246 (95, 88,
63). The single-includer bucket is what this reaches.

*Re-measured independently before merge*, because the split is what the restriction rests on.
mastodon: 81 concern modules, 44 single-includer, **34 shared**, 3 unseen -- the shared count exactly,
the rest within two of the figures above, the difference being how a nested `module` is attributed.
`Authorization` has **59** includers under `app/`, confirming D124's number to the digit. rails did
not reproduce: 178/77/79/22 against 246/95/88/63, and 246 sits above the 226 `extend
ActiveSupport::Concern` declarations that exist in its `.rb` files at all -- so that line counts some
wider population than this one does, and the enumeration here collapses same-named concerns across
gems (`Callbacks` is several modules), which the rails figure evidently did not. What survives both
countings is the only thing the decision needs: **two fifths to a half** of concern modules have a
single includer, and a third to a half are shared. The restriction is narrow, and it is not vacuous.

**A case it deliberately does not fix.** `extend Finders` gives `Account.find_it` from `def find_it`
in a module -- a *class* method whose definition carries `singleton: false`, so the singleton check
declines it even when the `inside` check would not. Still a reported half-rename, and a different
defect with a different shape.

*Reverses if:* the includer set stops being knowable -- at which point declining every mixin
definition, rather than only the shared ones, is the honest fallback.

## D124 - The hierarchy's search set grows through mixins as well as superclasses

**Decided.** `reachable_from` parses only files naming a class already known to be in the tree, and
iterates. Its docstring claimed the walk was "exact rather than approximate -- nothing is guessed,
only deferred until a name is known to matter". That held for inheritance and not for mixins: the
search set grew **only** through superclass links, so a module name never entered it and a file whose
only interesting line was `include Authorization` was never parsed.

**It was silent, and it failed in the unsafe direction.** D123 needs to know whether an unrelated
class shares a concern. Asked of a hierarchy that had not parsed the other includers, the answer was
a confident "no": on mastodon, the walk found **1 of the 59** classes that include `Authorization`,
and the whole mixin index held one entry. A gate that says "nobody else has this module" on the
strength of not having looked is worse than no gate, because it reads as a check.

**The fix is the link that was missing, not a bigger hammer.** A module is known once something
known mixes it in -- exactly as a subclass is known once its parent is. A file cannot include a
module without naming it, so naming the module reaches every includer there is. This keeps the
walk's economy and its exactness argument; it does not widen it to the whole repository.

**Measured against the alternative.** Dropping the per-round filter entirely (parse every candidate)
also closes the gap and costs, on `ActiveRecord::Base#save` over rails, 1.02s -> 1.11s minimum of
five. The mixin link costs 1.02s -> 1.04s, inside the noise, and on mastodon's `app/` 0.11s -> 0.12s.
Same correctness, an order of magnitude less cost, so the link wins.

**What it still cannot see.** A module mixed in by a file outside the walked path, or by a
computed/aliased constant. Those are the standing blind-spot contract, and the exposure is the one
D51 already accepts for an unseen subclass.

**The test that guards this has to put the other includer in its own file**, and the first one did
not. Written beside the anchor, the file is parsed because it names `Account`, so the sibling is found
whether the mixin link exists or not -- the e2e test passed with this decision reverted, which makes
it no guard at all. The same shape as the defect: an answer that looks checked and was not. It now
lives in a file naming nothing but the module, and fails without the link.

*Reverses if:* the cost stops being noise on a large repository, or the hierarchy gains a complete
index for another reason and the incremental walk goes away with it.

## D125 - A rename carries the writer call sites when, and only when, the writer came from a macro

**Decided.** `attr_accessor :label` renamed to `:caption` moves **two** methods, `label` and
`label=`, because one macro defines both. The rename moved the symbol and the reader call sites and
left `w.label = 1` behind -- reporting "2 site(s)" over a tree that raised
`undefined method 'label='`. The count was right and the tree was broken.

**The rule, in one sentence:** a rename carries `x.name = v` exactly when the hierarchy shows
`name=` comes from an `attr_accessor` / `attr_writer`, because that is precisely when the edit that
moved the reader has already moved the writer.

**The hand-written case is left alone, and that is not a hedge.** `def label` and `def label=` are
two methods; a caller renaming one may mean nothing by the other, and moving those call sites would
break a rename that is correct today. The testbed has said so since it was written --
`archived_account.rb`'s `def display_name=` is marked `GT:ignore`, "a writer shares the stem and
nothing else". The macro is the only thing that separates the two cases, so it is what the rule is
keyed on.

**`expand()` cannot answer this, which is why the gate is a constraint.** Rule expansion runs before
a single source is parsed, so whether `name=` is macro-defined is unknowable there. The gate rides
on the `$R` constraint, where the resolved receiver class already is, and is `#[serde(skip)]`: it is
not a knob a rule file can reach, because it exists to answer one question the designator notation
raises.

**It anchors no residue.** The rule's call name is `name=`, a different identifier from the one the
run is about -- and D99 makes `Widget#label=` unsayable as a designator, so `label=` is not a name
this account covers. Left in, the search reported the hand-written `def display_name=` that the
rename correctly left alone: a fourth false positive on a testbed budget of three.

**Only where a writer is spellable.** `$R.suspended? = $V` is a syntax error, and a pattern that
does not parse fails the whole run at `Engine::new` -- so every predicate rename died at exit 3
until the rule was gated on the name ending in an identifier character.

**Operator assignments move when both methods do, and are refused when only one does.**
`self.label += 1`, `w.label ||= 1` and `w&.label &&= x` are one message calling `label` and
`label=`, so the same gate decides them, with the other half of the answer: a site whose receiver
resolves and whose writer is not macro-defined would half-move, and is refused (exit 5, the whole
rename, through D120) rather than left calling a method that no longer exists. The hand-written
pair is the case this refuses; its writer callers stay untouched, as above. A site whose receiver
does not resolve is residue, a `call`, as a plain call is. One rule per operator, because the
operator is one of the node's atoms; each requires its operator in the prefilter, so the extra
rules walk only the files that spell it. Measured on rails: 172 operator-assignment call sites
against 8,173 plain attribute writes, 2.1%.

*Reverses if:* rwr can rename a hand-written writer alongside its reader (D99 refuses the
designator today). Then the hand-written pair moves as one edit and the refusal becomes a rename.

*Amended by D149:* the macro also decides the instance variable. An `attr_*` rename moves `@name`
with it, or refuses where it can neither move nor leave one.

## D126 - D122's guard was keyed on the literal macro name, and a macro rename is a definition

**Decided.** D122 says the trigger is "this rule group rewrote sites and none of them was a
definition", and `DEFINERS` has counted `attr_accessor` as defining a method since residue shipped.
The implementation read the *literal* call name of the pattern, which for the macro rules a
designator expands to is the metavariable `$MACRO` -- in `DEFINERS` under no spelling. So an
`attr_accessor` rename was recorded as having moved no definition and drew "moved call site(s) but
no definition" over a rename that was complete.

**The wording was right; the key was wrong.** The sentence is a true description of what the guard
means, and D122 argued its shape at length. What needed fixing is the answer fed to it, so the
answer is what changed: a metavariable in the macro position counts as a definer when every name its
constraint admits is in `DEFINERS`, read off that list rather than restated beside it.

**Which forced the macro allowlist apart.** `ON_THE_ENCLOSING_TABLE` mixed `attr_accessor` with
`private` and `module_function` -- definers with referrers -- so one rule could only ever answer
"sometimes". Split in two, the per-rule answer is exact and the shared rule id still groups them, so
a group whose `attr_accessor` fired is vouched for and a group where only `private :label` matched
is not.

**It still fires where it should.** An `attr_accessor` outside the walked path is the population
D122 exists for, and is now the case the e2e test pins.

## D127 - Hash entries match by key in any order; a rewrite never moves one

**Decided.** A hash or keyword-argument pattern matches its entries by key, in any order, and one
`**$REST` takes whatever no other entry matched, in source order. Default, not opt-in.

**Why default.** Ruby looks hash entries up by key, so a pattern that matched in source order was
answering a question no rule author asks. Writing a WebMock migration took about twenty rules, and
the largest multiplier was ordering: each keyword written in each position, two rests flanking every
key. Opt-in would leave the quiet failure in place -- a missed site looks exactly like an absent one
-- and every rule author would have to know the flag to get Ruby's own semantics. Matching is
observation; matching more cannot change a program.

**What can change a program is a rewrite that moves an entry.** Entries evaluate in source order
and a hash iterates in insertion order, which reaches `to_json`, header order and anything taking
`**opts`. So a match whose entries sat in another order than the pattern's may only be rewritten
where no node holding that hash is re-rendered from the template; otherwise the template's order
would replace the source's, and the file is refused (`Refusal::Reordered`).
`matcher::matches_in_order` is the test: re-match under the bindings already made, with entries
held to source order. Its failure is also what keeps a scattered rest -- `status` and `headers`
around a matched `body` -- from being spliced as one span with `body` inside it.

**So an out-of-order hash is diffed by key, not position** (`rewrite::entry_diff`). Each template
entry pairs with the pattern entry of the same key or rest, each pattern entry with the target
entries it matched; kept entries are diffed in place and dropped ones deleted with the separator
before them, or after them when they lead. The output order is therefore the source's, by
construction, and no placement rule is needed. It declines -- and the site is refused -- when the
template adds an entry or lists its entries in another order than the pattern's, when every entry
would go, or when a deletion would take a comment beside it (which may describe the neighbour) or a
heredoc body.

**It runs on in-order matches too, first.** Deleting an entry with its separator is the minimal
edit whatever order the match was in, and the positional path re-rendered the template instead --
so dropping a key from the middle of a multi-line call pulled its neighbours onto one line. Where
`entry_diff` declines on an in-order match, the positional path runs as before.

**Where order is meaning, it stays.** Positional arguments and arrays are untouched. A pattern with
two or more rests, or a splat or runtime key (below) written into the pattern, matches in order: a
second rest adds nothing but a position, so keeping it positional keeps every existing rule meaning
what it meant. A source hash holding `**opts`, a repeated literal key, or a key known only at runtime
-- `k =>`, `CONST =>`, `foo() =>`, `"#{a}" =>`; anything but a scalar literal -- does not match a
pattern that does not position its entries at all, because a later entry overrides an earlier one
and the key set behind `**opts` or the key behind `k` is unknowable -- dropping `status: 200` after
`**opts` or `k => 404` changes the status, and before it does not. A lone `**$REST` still matches
such a hash, having no key to claim. Keys compare as `node_eq` does, so
`status:` and `:status =>` are one key and `'status' =>` another.

*Reverses if:* a real rule needs a template to add or reorder entries on an out-of-order match --
which would call for a stated placement rule rather than the template's order by default.

## D128 - An edit tidies the whitespace at its own seam, and nowhere else

**Decided.** When rwr removes or inserts text it joins two pieces of source that were not written
to meet, and it takes licence to tidy the whitespace *at that seam* (`rewrite::seam::tidy`, run on
every planned edit):

- an emptied container closes up -- `foo(\n  status: 200\n)` becomes `foo()`;
- a line the deletion empties goes, newline and all;
- a deletion whose text began its own line takes the spaces and comma left before a closer on that
  line -- `status: 200 )` leaves `body: "abc")` -- while on a shared line they are the author's
  padding and stay, so `foo( a: 1 )` keeps its symmetry;
- a deletion leaves no trailing whitespace, and no edit leaves a doubled space mid-line.

**The boundary is the seam.** Only whitespace touching the edit moves, and never into a neighbouring
edit, so untouched code keeps its bytes and principle 6's minimal diff holds. A comment stops it:
the container rule will not join a line onto one carrying `# ...`, which would put code inside the
comment. Deletions next to a comment or heredoc are already refused before reaching here (D127).

**Why default rather than a toggle.** The alternative is output nobody would write by hand --
`x.to_return(\n  \n)`, `body: "abc" )` -- left for a formatter rwr does not own (D34). This is D34's
line restated for the edit's edges: repairing whitespace rwr itself disturbed is not imposing style.
No toggle until a concrete case shows the tidy is wrong.

*Reverses if:* a seam rule is found rewriting whitespace a reader would call style rather than
damage -- at which point that rule narrows, not the whole stance.

## D129 - A bare `*`, `**` or `&` is a wildcard a template can forward

**Decided.** A bare `*`, `**` or `&` in a pattern is Ruby's anonymous forwarding read as a wildcard:
`*` a run of arguments, `**` the hash entries nothing else matched, `&` a block-pass argument. In a
template it forwards exactly what the pattern's same sigil matched -- what `def m(*) = foo(*)` means
in Ruby. So `$S.to_return(status: 200, **)` -> `$S.to_return(**)` drops one key, and D127's in-place
edit and D128's seam tidy keep the rest where they stood.

**Why not just `**$REST`.** It is the same match, one name shorter and one concept fewer: a rule
that drops a key had to invent a name whose only job was to be written twice. The bare sigil
already means "whatever else was passed" to a rubyist, so the pattern reads as the Ruby it is.

**Still valid Ruby.** Ruby accepts anonymous forwarding only inside a method declaring it, so a
pattern that does not parse alone is parsed inside `def _(*, **, &)`. Prism, not the scanner,
decides: the scanner proposes each sigil that stands alone before `,` `)` `]` `}` `|` or the end,
and the parse must agree it is an anonymous argument or parameter. One inside a string, or one
writing the rest of a multiple assignment, is not forwarding and is refused or left literal. A
failure is reported from whichever parse got further, so a pattern the wrapper cannot hold -- a
`class` -- is described in terms of the pattern, not of a method nobody wrote.

**One of each.** A bare sigil binds under its own spelling, which no `$NAME` can collide with, so a
second of the same spelling would have to match the same nodes again or make the template's
forward ambiguous. Refused; name the others. A template sigil the pattern lacks has nothing to
forward and is a load error. In a `contains:` sub-pattern it is that pattern's own wildcard, not a
promise to agree with the outer one.

**Parameters.** In a parameter list `*` is a run of positional parameters, `**` of keyword ones,
`&` the block parameter or its absence. Keywords match by name in any order, as Ruby binds them,
and exactly: `legacy:` only a required keyword, `legacy: _` only an optional one. Positional
parameters are as exact: `$A` only a required one, `$A = _` only an optional one, `$A = 1` only that
default -- what each spells in Ruby. Without `&` the
target has no block parameter; alone, `*` is any parameter list, as `*$P` already was. A rewrite
diffs parameters by name like a hash, so `def fetch(*, legacy:, **) = _` -> `def fetch(*, **) = _`
deletes `legacy:` with its separator and keeps every other byte, as `def fetch($A, $B = _, *) = _`
-> `def fetch($A, *) = _` deletes the optional one; an emptied list takes its
parentheses. `_` in the same place on both sides keeps what it matched, and a lone `_` body takes an
empty one as `$B` does (D121).

**Out of scope.** `...` cannot sit beside `*`/`**` in a `def`, so it is not a wildcard. A literal
anonymous forwarding call `foo(*)` cannot be matched as itself; it never could be written as a
pattern, so nothing regresses.

*Reverses if:* a real rule needs a bare sigil to mean the literal anonymous forwarding it spells --
which would call for an escape rather than giving up the wildcard.

## D130 - A fixture another rule rewrote names that rule

**Decided.** A case runs the whole set (D69), so an earlier, wider rule can rewrite a later rule's
fixture: `$S.to_return(status: 200, **)` with no `where:` ahead of the same match narrowed by one.
The narrowed rule's `unchanged: true` case then fails with a diff and no culprit, which reads as an
rwr bug. So a failing `output:` or `unchanged:` case whose edits came from rules other than its own
names them, with their patterns, and `--json` carries them as `rewritten_by`. Each case is labelled
with the rule declaring it, numbered within that rule's `tests:`; rules sharing an id -- every rule in
a list file takes the file's -- are told apart as `shadow rule 2`.

**Why on failure, not as a shadowing warning.** Whether one rule shadows another is a question about
every source either could match, which rwr cannot answer from patterns without guessing. Which rule
edited this snippet is a fact the engine already records per rule. And a passing case another rule
rewrote is the whole-set behaviour D69 means to test, so it says nothing.

**D69 stands.** The set still runs whole; this only says who did what. A `finds:` miscount is not
attributed: findings carry the rule's id, which list-file rules share.

*Reverses if:* authors keep hitting shadowing that a passing fixture hides -- that would call for a
static overlap check, not for running a case against its own rule alone.

## D131 - `value:` lists literals written as Ruby, compared as `match:` compares them

**Decided.** `where: { $V: { value: [200, '"200"'] } }` admits a capture equal to one of the listed
literals. Each entry is Ruby source for one scalar literal -- integer, float, rational, imaginary,
string, symbol, `nil`, `true`, `false` -- and equality is D36's `node_eq`, the comparison `match:`
already applies to a literal written in the capture's place. So `value: [A, B]` means exactly the
two rules with `A` and `B` spelled into the pattern, and nothing a rule author has to learn
separately: `200` matches `0xC8` and `1_000` matches `1000` because `match: foo(200)` does; `"x"`
matches `'x'` for the same reason; `200` never matches `200.0` or `"200"`.

**Why Ruby source, not YAML values.** YAML has its own scalar types, and they are not Ruby's: no
symbols, `yes`/`on` booleans in 1.1, floats that print `1.0` as `1`, and one spelling for a string
whether or not it is quoted. Mapping those onto Ruby would be a second literal grammar to explain.
Patterns are Ruby; so are values.

**The trap, and how it surfaces.** YAML strips its own quotes before rwr sees the text, so `"200"`
in a rule file is Ruby's integer `200`. The Ruby string is `'"200"'`. Nothing at load time can see
which quote style YAML consumed, so the trap cannot be refused outright -- but the realistic slip
is listing both, `[200, "200"]`, and a list naming one value twice is refused with the quoting fix.
The docs lead with the quoted form.

**Refused at load.** An entry that is not one literal (a call, an interpolated string, a constant,
`$X`, two statements, a syntax error); an empty list; `value:` beside any other predicate, which
could only repeat or contradict it (as `name:` with `name_not:` is); and a
capture that cannot bind a value -- one that binds only a name, as `$M` in `$R.$M`, or a run, as
`*$A`. Each would otherwise be a rule that loads and silently never matches.

**A list only**, like `name:` and `type_not:`; one form to remember. Arrays and hashes are out:
nothing has asked for them, and `match:` already spells a whole literal structure.

*Reverses if:* rules need a value spelled differently from how `match:` compares it -- `0xC8` but
not `200` -- which would be a spelling predicate, not a change to this one.

## D132 - Ruby and Python; not general multi-language

**Decided.** rwr's scope is Ruby **and** Python. Python is parsed with ruff's parser and resolved
by a scope module of rwr's own, verified against CPython. Every first principle applies to Python
unchanged: refuse rather than guess, never drop an edit silently, report blind spots
unconditionally, splice only through an effective range. Generality beyond these two languages
stays a non-goal: each language costs a parser decision, a matcher, a range discipline, a residue
model and a corpus, and the product is depth in every one of them.

**Parser: `ruff_python_parser`, pinned exactly.** Measured on six repositories (django,
sqlalchemy, pytest, graphql-core, isort, peewee; about 4,000 files) with CPython 3.15's `ast` as
the oracle: every valid file parses, and the two failures are files CPython rejects too. Every node
carries a byte range, and re-parsing each of about 2.3M expression slices gave back a structurally
equal tree (`ComparableExpr`) every time. The only exceptions were `*x`, `a:b` and a tuple holding a
slice, which are not standalone expressions in Python either. A match run agreed with CPython's
count exactly, and every spliced file re-parsed. The parser is published on crates.io as an
"internal component" at 0.0.x, so its API may break on any bump: pin `=`, and upgrade deliberately.
This is the D1 argument made again: use the language's own grammar, or the closest faithful
implementation of it.

**Rejected: LibCST.** Its Rust crate is lossless and published, but its nodes carry no byte
positions. Matching works without them; splicing does not. Recovering ranges reached about 95% of
expressions, and the remainder fails safe but fails.
**Rejected: tree-sitter-python.** It is a community grammar that lags new syntax, and its tree is
loosely typed. Fine for rq's breadth; wrong for rwr's depth.

**Semantics: a scope resolver of our own, not ty's.** ty's `ty_python_core` works: driven
through a small salsa database, 99.97% of name reads on django's package resolve to a binding
or a builtin. It is not adopted, for three reasons. salsa is incremental-computation machinery for
an editor, and rwr keeps no state between runs (D5), so salsa is pure cost: an exact pin (the
published crate fails to build against salsa 0.28.7, a patch release) and about 90 more crates. It is
flow-sensitive because a type checker needs a variable's type at each point, while a rename needs
only which binding a name denotes, which Python decides by scope. And it answers optimistically:
`globals()[name]`, `exec` and a star import from an unresolvable module are not reported, while
rwr must report them. `ruff_python_semantic` is not usable standalone; the code that populates it
is private to ruff's linter.

The resolver covers what renames need: scopes and bindings under Python's rules (local, enclosing,
global, builtin; class bodies invisible to nested functions; `global`/`nonlocal`; comprehension
and lambda scopes; `:=` binding in the enclosing function; PEP 695 annotation scopes; `del`,
`except ... as` unbinding, `match` captures), class-wide `self` attributes, imports within the
repository, and a blind-spot account. It borrows design from ty where ty is right (scope and
symbol-table shape) and is verified, not argued: **CPython's `symtable` is the oracle**, run over
every corpus file, and disagreement is a test failure. It is held to name identity per scope plus
blind spots. Borrowing from ty must not grow into flow analysis.

**Two pipelines, one account.** "One evaluator" (architecture.md §3) means a fixture exercises
the code that ships. It does not mean one matcher across languages. Prism's borrowed nodes and
ruff's owned AST share no useful node trait, and a matcher generic over both would be worse than
either concrete one. So each language has its own parse, match and splice. What they share is the
**total account**: suppression filtering, `--diff` scoping, and the counting that labels every
file, match and occurrence. That bookkeeping is wound through `Engine::scan` today. It is not
extracted ahead of time from one example. Python's scan is first written as a deliberate copy, and
then the parts the two copies actually share are extracted into one ledger. Two hand-kept accounts
would double the bug class architecture.md §6 already names.

**Order, and the gate.** File classification and the `lang:` rule key come first, with Python
rules refused by a diagnostic until a Python pipeline exists. Then `find`, which needs no
semantics (syntax works without semantics). Then `check`/`rewrite`, then the extracted ledger, then
Python residue, then the resolver. **Python rewrites do not ship until the D14 discipline has a
Python counterpart, proven on the corpora**: indentation is Python's heredoc. A template
re-indented one level too shallow moves the following lines out of their block and still parses.
Deleting a block's only statement needs a `pass`. `verify` catches neither. So: identity-rewrite
and re-indentation property tests across the corpora first, and an effective range covering
parentheses, decorators and trailing comments, with an indentation invariant the types enforce.

**Measured: the line-level discipline holds; naive re-indentation does not.** Over the six
corpora, each of 468,393 statements was deleted in turn (with a `pass` inserted when it was alone
in its block), and the result was compared to the original tree minus that statement: every one
was equal. Each statement was also wrapped in `if True:` and indented one level, and compared to
the original tree with that statement wrapped. A naive re-indenter, which prefixes every line,
produced 28,400 wrong trees (6%), **all of which parsed**. The usual cause is a multi-line string,
whose value silently gains the indentation. A string-aware re-indenter, which skips lines that
begin inside a string token, produced 0 wrong trees. Its one subtlety: an f-string's content
token ends exactly where its closing quote begins, so a line starting at that offset is still
inside the literal. Getting that boundary wrong was the only failure, and only on exactly those
lines. A decorated definition's range already includes its decorators. Only the 80 statements
that do not begin their own line (`if x: y`) were left untested; Python's effective range refuses
them until it handles them.

**D11 amended.** D11 kept rq and rwr apart at the code level, partly because rq is tree-sitter.
The Python resolver is built on ruff's AST, so rq can reuse it only by moving its Python support to
ruff, as it moved Ruby to Prism. That is the intended route. Until rq actually has a branch
consuming the resolver, D11 stands, and the resolver stays a module in rwr with a narrow interface
(ruff AST in; scopes, bindings and blind spots out as byte ranges) and no `crate::` imports.

**Templates stay ERB.** The template extensions (`erb`, `haml`, `slim`, `rhtml`, `erubi`,
`liquid`; `TEMPLATE_EXTENSIONS` in `src/source/mod.rs`) are walked as embedded Ruby.
Django and Jinja templates are out of scope, so a Python-only run must not text-search them and
report them as Ruby template residue. That would claim a blind spot rwr does not have.

**The oracle stays out of the default test run.** `symtable` needs a Python interpreter. Its
answers are pinned as small fixtures for `cargo test`, and the full corpus comparison runs as a
separate job.

**Not built: type inference.** Receiver types (`obj.save()` where syntax cannot say what `obj`
is) need inference, which neither ty's index nor ours provides.

*Reverses if:* a real Python rename needs receiver types the resolver cannot give. Look at ty's
inference (`ty_python_semantic`) before writing one. Or if ruff's parser stops being published, or
its ranges stop being exact on the corpora. Then the choice is a pinned vendored copy or LibCST with
a span patch, decided by measurement as this one was.

## D133 - Python `find`: both languages by default, one spelling, refuse what it cannot match

**Decided.** The first Python capability under D132. `find` walks Ruby and Python together and
parses each file by its extension. `--lang ruby|python` is an optional filter. There is no
required flag, because a mixed repository is one codebase to the person searching it.

**The pattern is prepared once per language.** Where it is a single expression, that language's
files are searched with that language's parse. Where it is not, and that language has files in
scope, the files are counted under `not_searched` with the parse error as the reason, in text and
JSON alike. If it searches nothing that is in scope, it is a pattern error (exit 3). A language
with no files in scope is never mentioned. That keeps a Ruby-only repository's output identical to
before apart from the new schema fields, with the same Ruby error for a pattern that is only valid
Python. With no files at all, Ruby stands in, so an empty scope gives the error it always did.
`$S[$A:$B]` turned out to be valid Ruby (a keyword argument), which shows that "only valid in one"
has to be decided by each parser, not by how the pattern looks.

**Designators are Ruby's notation.** `Account#name` runs the Ruby rule set (D95), and the Python
files in scope are counted as not searched. With `--lang python` alone it is refused (exit 5).
`#` is a comment in Python too, so the argument can only have meant a Ruby method. The `.` form is
the exception: `Account.objects` is an ordinary Python attribute, so under `--lang python` it is
read as one.

**Spelling: D32's, unchanged.** `$NAME`, `*$NAME`, `_` and `*_`, so an agent learns one
spelling. Placeholders are substituted before parsing, as in D18. A spelling inside a string or
comment stays text, decided by ruff's own tokens, so `"_".join($X)` matches the literal `"_"`. A
pattern containing the placeholder prefix `__rwr_` is refused. `_` collides with gettext's
`_("...")` as Ruby's `_` collides with real `_` variables: the same trade D32 made, for the same
reason. A plain `$A` binds a starred element (`*xs`) as Ruby's binds a splat; where a template may
write it is D141's rule.

**A lone run means what it means in Ruby.** In Ruby, keyword arguments are a trailing hash, so
`foo(*_)` matches `foo(a: 1)`, `foo(1, b: 2)` and `foo(1)`. Python keeps them apart, and reading
`*` the way Python does made `$X.filter(*$A).first()` find nothing on django, whose `filter` calls
are all keywords. That is a silent "nothing there" for the most natural pattern an agent writes.
So the pattern means what it means in Ruby: a call pattern that names no keyword argument, has no
`**` metavariable and ends in a run lets that run take the call's keyword arguments too. `f(*_)`
is any call to `f`. Once a pattern names a keyword or has `**$K`, the split is Python's:
positional arguments to `*`, keywords the pattern does not name to `**$K` (new, Python only). A
run that is not last (`f(*_, $X)`) is positional only, which keeps the capture contiguous.

**What such a run captures.** Its positional elements and the keyword arguments together. Keyword
arguments follow the positional ones in a call, except for a `*x` unpacking after them, which a
trailing run also takes, so the capture is the tail of the argument list. Its span runs from the
first element taken to the last, in source order, so a later rewrite splicing through it replaces
every argument it took (`f($X, *$A)` over `f(1, 2, k=3, **m)` captures `2, k=3, **m`). A repeated
run compares both halves. Pinned by `matcher::tests::a_trailing_run_captures_the_whole_argument_span`.

Cross-check: `$X.filter(*$A).first()` and `$X.filter(*$A, **$K).first()` both give 7 on django
and 62 on sqlalchemy, the reference counts. Keyword arguments match by name, in any order (D127's
argument: they are a mapping), and `**x` unpackings keep their relative order.

**Matcher: field-wise where a metavariable is, `ComparableExpr` elsewhere.** A pattern subtree
with no placeholder is compared with ruff's location-free structural equality. A subtree with one
is matched field by field over the common expression nodes. A repeated name binds AST-equal values
(D16, `ComparableExpr` again). There is no generic node trait (D132). Every match is reported,
nested ones included (D15).

**Refuse up front, never approximate.** Each of these is refused, exit 3, with the construct named:
a statement pattern, a placeholder inside a comprehension, f-string or lambda parameter list, a
placeholder keyword name, a run outside a sequence (`a *$B` suggests a space), or more than one
`**` per call. The general guard is a count: every substituted placeholder must be seen by the
validator in a position the matcher honours, so a position nobody thought of is refused rather than
silently ignored.

**The account.** An unparseable or non-UTF-8 `.py` is listed in `unparsed`, under its own line in
text output. `--diff`/`--since` filter Python matches by their lines. Residue and `# rwr:ignore`
directives are not computed for Python, and `not_computed` says so, with a stderr line in text mode,
whenever Python files were searched. Schema 7: `lang` on every row, plus `languages`,
`not_searched` and `not_computed`.

**Stack.** ruff's parser and the search recurse, and a 10,000-deep file overflowed a 2 MiB stack
in testing, which aborts the whole run. The Python scan runs on a rayon pool with 256 MiB stacks.
That is virtual memory, so it is cheap, and it is pinned by
`python::tests::deep_nesting_does_not_abort`. The Ruby scan has the same exposure and is not
changed here.

**No prefilter for Python.** Measured on django: the walk takes 75 ms and parsing and matching all
2,931 files takes 90 ms. Following D92, nothing restates the matcher until a measurement asks for
it.

*Reverses if:* patterns need "positional arguments only, and no keywords", which a lone run can no
longer say. Then that needs a spelling of its own, because Ruby parity for `f(*_)` stays. Or if a
mixed repository's `not_searched` turns out to be noise rather than signal.

## D134 - Python directives: Ruby's rule, one implementation, Python's shapes mapped onto it

**Decided.** Amends D133's `not_computed`. `# rwr:ignore` in a Python file means exactly what it
means in Ruby (D72). An agent that learned it on one language gets the same coverage on the other,
because the part that decides coverage exists once.

**One attachment, two inputs.** `suppress::attach` owns everything about a directive except two
language facts: where the comments are, and which spans are statements. Ruby passes Prism's
comments and the children of each `StatementsNode`. Python passes ruff's `Comment` tokens and every
statement at every depth. Both offer their statements to `suppress::Units`, which keeps the widest
one starting on each line. So the blank-line stop, comment skipping, rule-name parsing, malformed
reporting and narrowest-wins resolution cannot drift between languages. Comments come from the
tokenizer, so a marker inside a string, including a triple-quoted one or an f-string, is never a
directive.

**Python's shapes, each mapped to its nearest Ruby analogue.** Pinned in a table that runs every
shape in both languages and asserts the same answer (`python::directives::tests::scope_units_match_ruby`):

| Shape | Covers | Ruby analogue |
|---|---|---|
| above a decorated `def`/`class` | the definition, decorators included | above `memoize def m` |
| on the `def`/`class` line of a decorated one, or directly above it below the decorators | the same definition | `memoize def m # rwr:ignore` covers the whole call |
| between two decorators | nothing, so it reports stale | a line inside a statement starts nothing |
| trailing an `if x:` / `while x:` / `def` header | the whole compound statement | trailing `if x` / `while x` / `def m` |
| trailing `else:` / `elif y:` | nothing | `else` / `elsif` start no statement in Prism either |
| above the first statement or a module docstring | that statement only | architecture §5's whole-file trap |

The decorated header is the one place Python offers an extra unit. ruff starts a decorated
definition at its first decorator, so under the bare rule the `def` line would start nothing, and
`def m():  # rwr:ignore x` (the most natural spelling in Python) would cover nothing at all. The
header names one definition unambiguously, so offering it is not a guess. In Ruby, the decorator
and the `def` share a line, and there the directive already covers both.

**No file-level form.** Ruby has none, deliberately (D72's "no block form"), so Python has none.

**`find` reads no directives in either language.** A bare pattern has no rule id for a directive to
name (D72), and Python cannot take a designator (D133). So the Python `find` audit is empty for the
same reason Ruby's is. `not_computed` lists only `residue`. Listing `suppressions` there implied
that Python lacked something a Ruby `find` has, and it lacks nothing. Directives take effect when
Python `check`/`rewrite` call `python::directives::directives`.

*Reverses if:* Python users routinely put directives between decorators, or on `elif`/`else` lines,
and expect them to cover something. That would argue for a wider Python unit, but only together
with the same change to Ruby's `elsif`/`else`, never for Python alone.

## D135 - Python `check` and `rewrite`: `lang:` on rules, whole-site re-rendering, verified twice

**Decided.** The second Python capability under D132, after `find` (D133).

**Rule files say `lang: ruby | python`, default `ruby`.** Every existing rule and the shipped pack
keep their meaning, and a Ruby rule never touches a `.py` file: many Ruby patterns also parse as
Python with another meaning (`puts($X)`, `$D.has_key($K)`), so inferring a rule file's language
from its pattern would rewrite code the author never meant. A file holds one language, because a
file is one unit (D54) and its fixtures run the whole set (D69): a mixed set has no one language
to read a snippet in.

**An inline pattern is inferred per file, as `find` does.** `rwr check|rewrite '<pattern>' -r
'<template>'` becomes one rule per language and runs wherever pattern and template are both valid;
a language where they are not is counted under `not_searched`, only when it has files in scope.
With no files at all Ruby stands in, so an empty scope errors as before. That needs the Ruby
template checked up front for an inline run (the Ruby engine otherwise first meets it at
`verify`), so an inline template that is not valid Ruby is a pattern error (exit 3) where it was a
refusal per file (exit 5). A method designator stays Ruby, and its Python files are counted under
`not_searched` by every verb.

**Keys.** A Python rule keeps what is language-neutral: `match:`, `rewrite:`, `where:` with
`name:` and `name_not:` (on identifier-shaped captures: an attribute's name or a bare name) and
`value:` (Python literals compared with `ComparableExpr`, as `match:` compares; D131's load checks
carried over), `tests:`, `unsafe:`, ids. Refused at load, naming the key: `type:`, `type_not:`,
`kind:`, `subclasses:`, `is:`, `length:`, every `scope:` key, `ruby:`, and the `method:`/`rename:`
shorthand -- each reads Ruby semantics, and Python renames wait for the resolver. `contains:` and
`same_name_as:` are syntactic and refused until they are built. A key that loads and does nothing
is the failure this avoids. `where:` predicates run inside the matcher's backtracking, as Q13
requires of Ruby. Templates must be one expression; deletion is refused, since removing an
expression is a statement-level edit and none exist yet. A template comment no bracket of the
template's own closes off is refused at load: spliced mid-line it comments out the rest of the
line. Refusing is the one rule that holds at every site; dropping it silently discards text the
author wrote, and keeping it is safe only where nothing follows on the line, which makes the
outcome depend on the site. Ruby applies the same rule (D140).

**Every site re-renders whole.** The edit replaces the matched expression's own range with the
template, each capture spliced in as its own source text, so a capture keeps its bytes and its
internal layout. What the template spells out is written the template's way. This is less minimal
than Ruby's structural diff and was chosen because it is small enough to verify completely; a
minimal Python diff can come later. A rendering AST-equal to the site, and any template equal to
its pattern, writes nothing, so the identity rewrite is byte-identical (pinned in
`python::rewrite::tests::identity_is_byte_identical`).

**Parentheses: the splice never owns the enclosing ones.** ruff's expression range excludes them,
so `(a.add(b))` keeps its pair whatever replaces `a.add(b)`, and nothing can unbalance or double
them. rwr adds parentheses in exactly two places, each decided by a reparse rather than by a
precedence table: around a capture when the rendering does not read back as its template with that
capture (`$X * 2` with `a + b`; never around a run, which is not an expression, except a lone
generator that was borrowing its call's parentheses), and around the whole edit when, spliced, the
file does not read back as the original with that site replaced by its rendering
(`a.add(b) * 2` -> `(a + b) * 2`). One pair, then the reparse
decides again; otherwise the file is refused. A template's own enclosing parentheses (`($X + 1)`,
`(b := $X)`, a chain broken across lines) are written as spelled, and what must stand is the
expression inside them. A tuple's or generator's range includes its parentheses, so a bare-tuple
template (`$X, 1`) stands inside the pair rwr adds (`f((a, 1))`). `with` is the exception, since
`with (a, 1):` is two context managers: there one pair is not enough, and the file is refused.

**Verified twice.** First the rendering alone: it must match its own template with every capture
AST-equal to what it captured -- which is how a capture landing at another precedence is caught.
Then the file: it must reparse to the original module with each site replaced by its rendering and
nothing else changed, compared statement by statement with `ComparableStmt`. Checking only that
each edit stood where it landed passed a template's trailing comment that swallowed the rest of
its line (`resp = http.get(url)  # note.json()`, exit 0); comparing the whole module catches that
and every other way an edit can disturb the code beside it. Anything else discards the file's
whole transformation and refuses it, reported, exit 5 (Ruby's contract, DESIGN.md §7).

**Indentation (D132's gate).** A multi-line template has each line after its first indented to the
line the match starts on, except a line that begins strictly inside a string token. An f-string or
t-string counts whole, from its start token to its end token, so the content-token boundary D132
measured -- a line starting exactly at the closing quote -- is inside. Pinned by
`python::rewrite::tests::reindentation_skips_lines_inside_strings`, which also shows the naive
re-indenter producing a different, parsing tree. Lines inside brackets ignore indentation, so for
an expression only the string case can change meaning. A template's newlines are written in the
line ending of the line it lands on. In a CRLF file the rendering is checked against the template
spelled with CRLF, because ruff keeps `\r\n` in a string's value where CPython reads `\n`.

**Refused rather than guessed, per file:** keyword arguments that matched in another order than
the source has them, or a positional argument written after a keyword (re-rendering would change
evaluation order; D127); a `**$K` whose keywords another argument separates; a comment inside the
match that no written-back capture contains; a quote, backslash, `#` or newline the template itself
writes inside an f-string's braces, which Python before 3.12 rejects (a capture's own text was
already valid there, wherever the template puts it in the same field); any edit inside an f-string's `{expr=}` field,
which prints its own source text, so the output changes while both verifications, which compare
trees, pass. A match inside an edit already made is dropped
and counted (D15, exit 4) without being rendered -- rendering every level of a deep nest would cost
the square of its depth -- so it is counted whether or not it would have changed anything, which can
only overstate what a rerun has left.

**The account.** `python::Engine::scan` returns the Ruby engine's `ScanOutcome`/`Scanned`, so
refusals, deferred matches, rejections under `-e`, `wrote_beyond_scope` and the `# rwr:ignore` audit
(D134's directives, in Ruby's scope-then-directive order) reach the fields Ruby fills, in both output
planes. Each rule sees the text earlier rules wrote, but scopes, accepts and reports in the file's
own coordinates, refusals included: an offset maps back through every earlier rule's edits, and text a rule wrote maps
to the span it replaced. Otherwise, once a rule changes the line count, `--diff` skips or
over-applies later rules' sites and the report names lines the file does not have. Directives are
read once, from the file, so a template that writes a comment-bearing capture twice does not make a
second directive, nor shift the identity of the ones after it. Residue does not apply, because a Python rule moves no name (D7). Schema 8: `check` and
`rewrite` gain `languages`, `not_searched` and `not_computed`, and `findings` rows carry `lang`.
`rwr test` routes each fixture to its language's engine (`invalid_python` when the snippet does not
parse) and maps attribution back to the file's rule order, so D130 holds.

*Reverses if:* whole-site re-rendering turns out to rewrite layout people care about often enough
to block adoption -- then a minimal, field-wise diff replaces it, keeping both verifications. Or a
real rule needs `contains:`/`same_name_as:`, which only need porting.

## D136 - The account across languages: every refusal in the document, searching nothing is exit 3

**Decided.** Amends D133 and D135 where a mixed or one-language run could end looking clean
while it had done less than asked.

**Every refusal reaches `-j`.** `refused: [{file, line?, reason}]` on every verb's document (schema
9), Ruby and Python alike. A refused file was named only on stderr, so a script saw an empty
`changed` and exit 5 with no account of where or why. `line` comes from the refusal itself
(`engine::Refusal`), which each engine builds from the position it refused at, and is absent when
the refusal has none -- a whole-file reason or a byte offset: a guessed line is worse than none. An
ERB refusal is planned against the stitched Ruby, so its place is mapped back through the fragment
map (`erb::refusal`) and names the template's own line and column, never the stitched program's. A rename refused whole
(D110, D120) no longer returns before the report: it writes nothing, emits its document with
`changed` empty, and lists the files or directives that caused it.

**A declined Python template is a refusal where it declines a site.** An inline run in a mixed tree
whose Python template rwr will not write -- a deletion, a statement, Ruby that is not Python syntax
(`g($X) if $X`) -- did the Ruby half, counted the Python files under `not_searched` and exited 0.
Now the pattern is searched in Python, and each file holding a matched site is refused, as a
declined file is (exit 5, `refused`); the Ruby half is still written, as with any per-file refusal.
Exit 5 rather than 3 because work was done and part of it declined, which is what 5 already means
for a declined file; 3 says nothing ran because the argument is wrong, and it stays the answer when
no language can run at all, matching a rule file refused at load. Where Python has no matched site,
nothing was declined and the exit is the verb's own. A *pattern* Python cannot match -- not Python
syntax, a statement, a placeholder the matcher does not take -- establishes no site, so it stays
under `not_searched` as on `find` (D133), named by its own message rather than "rule is not a rule"
or "not valid Python". Making it exit 5 was tried and measured against the docs' own examples: `rwr
'return nil'` in a repository with one `.py` file exited 5, since `return nil` is a Python
statement, and with no `--lang` on `check`/`rewrite` nobody could opt out of the false alarm.

**A rule set says which languages it had no rule for.** A rule file holds one language (D135), so
a Ruby pack over a tree with Python files leaves those files unsearched. They are counted under
`not_searched` with the reason, the same entry an inline pattern gets. A language with no files in
scope is still never mentioned, so a Ruby-only repository's output is unchanged.

**Searching nothing in scope is exit 3 under every verb.** D133 already made it a pattern error for
an inline pattern valid nowhere in scope; it now holds for a rule set with no rule for any language
present and for a method designator over Python files only, which exited 0 under `check`/`rewrite`
and 1 under `find`. The document is still emitted, with `languages: []` and the files in
`not_searched`, followed by "nothing in scope was searched" on stderr. Searched-and-found-nothing
keeps its verb's clean code. No files at all is not this case: it searches nothing because there is
nothing, which is how `--diff` with no changes must read. The same holds per language: under `--diff`/`--since`, a
language the rule set has rules for, whose files the tree holds but the change did not touch, had
nothing to search. A Ruby pack on a Python-only change exits clean, with the Python files still under
`not_searched`, or the documented `rwr check all --since main` gate fails every Python-only pull
request in a mixed repository. A pack for a language the tree does not hold at all is still exit 3. `find --lang ruby` puts Python files out
of scope, so a designator there no longer counts them.

**A match's one-line `text` drops its comments.** Joining a multi-line match put the code after a
trailing comment inside it (`log_warn("x"  # note)`), in Ruby as in Python. Each language passes
its parser's comment ranges and they are left out; without them the text stops at the first line
that may hold one and is marked cut, so it is shorter but never wrong.

**`vendor/` is skipped for Python too.** It holds vendored code in any language, and a Ruby app's
`vendor/bundle` can ship `.py` files. `tmp` and `log` stay Ruby-only, since they are ordinary
Python package names.

*Reverses if:* a real workflow points one rule pack at mixed trees on purpose and finds the
`not_searched` entry noise. Then the entry could move behind the rule pack's own declaration of the
languages it covers, never behind a flag.

## D137 - Rails' `tmp` and `log` are skipped at the repository root only

**Decided.** `vendor` and `node_modules` stay excluded as any path component: a plugin's own
`vendor/` holds vendored code (274 such `.rb` files on discourse, every one under
`plugins/*/vendor/`). `tmp` and `log` are a Rails app's runtime directories and exist only at its
root; deeper down they are source. Measured before the change, the only `.rb` files under a `tmp` or
`log` component anywhere but the root were real code (discourse: 2, both
`plugins/discourse-workflows/.../nodes/log/`; mastodon and rails: 0), silently skipped by every
verb.

**The anchor is the git root, falling back to the walk root.** Anchoring on the walk root alone
would make the same file searched from `.` and skipped from `lib/nodes`, where its `log/` becomes
the first component. So the root dirs are skipped only when the walk root *is* its repository's
root (or is in no repository). A walk root inside the repository never reaches the root's `tmp/`
and `log/`, and a walk root that is `tmp/` itself is searched, as a directory named on the command
line always was. Exclusions are judged only against the walk root a path is under; against another
root, every directory above the file counted as a component.

*Reverses if:* a real repository keeps generated Ruby under a nested `tmp/` or `log/` (a Rails
engine's `test/dummy/tmp`, say) often enough to matter. Then that path joins the list by name,
never by widening back to any component.

## D138 - Opt-in rule families: an `OPTIONAL` file keeps a family out of `all`

**Decided.** `all` stays the set anyone can run without choosing (D57). A built-in family whose
findings are worth having but not worth imposing -- `slop`, the first -- carries an `OPTIONAL` file
in its directory, and `all` leaves it out. Naming it (`rwr check slop`) runs it as any family runs.

**The marker is the family's, and a file.** The choice is about the family, so it is not repeated
in each rule, where a new rule could forget it and leak into `all`. `build.rs` reads the marker
beside the rules it embeds, so the list cannot drift from the directories.

**Left out is reported, not hidden.** Resolution marks an opt-in family's rules when `all` reached
them; the run partitions them off and says on stderr that the family is opt-in, as it reports
unsafe rules held back, because a family not run must not read as a family that found nothing.
`rwr test all` still runs their fixtures: whether a run includes a rule is application-time policy,
as `unsafe:` holdback is, and a fixture tests what the rule does.

**A user's own pack has no `all`,** so the marker means nothing there; pointing at a directory runs
everything in it.

*Reverses if:* a second axis of opt-in appears (per rule rather than per family), or the families
in `all` become something users pick from routinely. Then selection wants a real expression, not a
marker file.

## D139 - `review:` marks a finding worth a look, not necessarily wrong

**Decided.** A rule key, modelled on `unsafe:`: present means review, and the value is the reason,
which must say what makes a finding real. A review rule's findings print in their own block,
labelled "worth a look, not necessarily wrong", under the reason; `-j` carries the reason on each
such finding as `review`, absent on every other finding. They do not make `check` exit 1. A plain
finding in the same run still does.

**Why a key and not a softer exit or a flag.** Some shapes hide real bugs at a rate worth reading
and not worth gating on: a broad rescue whose body is `nil` hid misspelt `unlink` calls in a real
app's import scripts, among many deliberate best-effort cleanups. A lint like that gates nothing
useful -- it fails every build until someone turns it off, and takes its true positives with it.
What it can do is admit what it cannot know and say what to check, which is a property of the
rule, so it lives in the rule file beside `unsafe:` (D57: no options, the rule *is* the option).

**Independent of opt-in.** Opt-in (the family's `OPTIONAL`) decides whether `all` runs a rule;
review decides what its findings mean. `slop` is both; a review rule could ship in `all`, and an
opt-in family could gate.

**Not with `rewrite:` -- refused at load.** A review finding is a question and a rewrite is an
answer. A rewrite that might be wrong is what `unsafe:` describes; a rewrite whose match might not
be a problem at all should not write anything. Refusing beats either reading of the pair.

**Rules sharing an id agree on it, checked at load.** A finding reports under its rule's id, and a
set (D54) reports as one rule, so a set half marked would print one block's reason over the other
half's findings. Rules that name themselves apart need not agree.

**`rwr test` is unchanged.** `finds:` counts every finding, review or not: a fixture pins what the
rule matches, and whether a match gates is how a run reads it, as with `unsafe:` holdback (D69).

**JSON: additive, schema unchanged.** `review` is absent unless set, so a document with no review
rule in it is byte-for-byte what it was, and a consumer that never heard of the field reads every
finding as it did before. The one it then misreads is the consumer that gates on
`findings.length` rather than the exit code, and only for a rule it chose to run.

*Reverses if:* review findings become a significant share of what users run and a consumer gating
on `findings` is surprised often enough to matter. Then review findings move to their own array and
the schema number moves with them.

## D140 - Ruby rewrites: the whole file is verified, template comments, the file's coordinates

**Decided.** Three changes that close the Ruby half of what D135 settled for Python.

**The rewritten file must be the original with only the sites changed.** `rewrite::check` parses a
rule's result once and asks three questions: does it parse, is each site what the template
describes (`template_holds`), and is the tree outside the sites the original's. The last compares
with `compare`'s equality, locations ignored, each matched span a hole. A deletion's site vanishes,
and so does a statements, arguments or keyword-hash list it empties, because Prism drops those
nodes rather than keeping them empty; an empty one is ignored on both sides. Before it, 0.7.0
wrote `resp = http.get(url)  # TODO: check.json` and exited 0: the file parsed and the site
matched its template, and nothing asked about the `.json` beside it. A template comment is the
instance; the check is for the class, so an operator rebinding its neighbour or anything not yet
thought of fails the same way. On mastodon and discourse, `rewrite all --unsafe` writes
byte-identical trees with and without it and refuses no file; the result is parsed once where the
two older checks parsed it twice.

What the comparison does not see: Prism flags (`&.` versus `.`) are not atoms, so a change only
there would pass. It cannot arise from bytes outside an edit, which are copied verbatim; only from
how they reparse, which the variant and atom comparison covers.

**A template that ends in a comment is refused at load; any other comment is written.** Spliced
mid-line, a comment the template ends in swallows the rest of each site's line, and `=begin`/`=end`
closing a template does the same. Python's rule says "outside the template's own brackets"; in
Python that is the same set, since a newline outside brackets ends the expression. A Ruby
expression continues past a newline (`new($X) # why` / `.then`), so the rule is stated as where the
text ends. A comment with template after it is written, so a template carrying one is rendered
whole: the structural diff edits nodes, a comment is in none, and diffing dropped it whenever
pattern and template agreed in shape.

**A later rule works in the file's coordinates.** Each generation rewrites `current`; every offset
a later rule computes goes back through `rewrite::Origin` before it is scoped by `--diff`, meets a
directive, or is reported, and refusals carry offsets that the engine places
(`Refusal::locate`). Directives are read once, from the file. A template is held to the same:
an offset in the stitched program goes through the fragment map to the template text the rule read,
then through the same `Origin` to the template as written -- scope, findings, residue, refusals and
`wrote_beyond_scope` alike. Before, a site on a changed line
after a deletion rule was skipped silently, findings and refusals named the rewritten text's lines,
and a directive deleted along with its code was never reported stale.

*Reverses if:* the outside check refuses correct work a real rule needs -- a site whose edit
reaches outside its matched span by design. Then that edit's span joins the holes; the check is
not loosened to a per-site lookup.

## D141 - A capture bound to a splat is written only where it spreads, in both languages

**Decided.** Amends D32's `$NAME` and D133's Python spelling. A plain `$A` binds a splat as one
node: Python's `*xs`, Ruby's `*xs`, `**h` and bare `k: 1` (Prism's `SplatNode`, `KeywordHashNode`,
and `AssocSplatNode` where a bare `$X` meets one). A rename written `f($A)` then reaches every call,
which is the recall a user expects. Python's `**kw` is a keyword argument in ruff's tree, and a
positional `$A` takes no keyword argument (`k=1` neither); `**$K` takes it.

**Where it may be written is the template's slot, decided per occurrence.** A splat is not a value,
so written where it does not spread it reads with another meaning (`x = *xs` is an array, `[k: 1]` a
hash) or not at all. One rule, `crate::splat`, for both languages:

| capture holds | may be written as |
|---|---|
| `*xs` | a call argument, or a list element (Ruby array; Python list, tuple, set) |
| Ruby `**h` / `k: 1` | a call's last argument only |

Anywhere else -- an operand, a receiver, an assignment's value, a hash value, a keyword argument's
value, a subscript (Python), a conditional, a string interpolation, the template's root -- refuses
the file, naming the capture, the splat's text and its line (D136's `refused`). `g(h($A))` is
allowed: the splat spreads into `h`, the owner's call. A call argument in Ruby is an argument of a
call that takes an argument list: a named method, `[]`, anything parenthesized, `super`, `yield`.
Prism spells an operator (`a + b`) and an attribute write (`a.b = v`) as calls too; neither takes a
splat there, and the value of `x[k] = v` is not an argument. `return`/`break`/`next` take
arguments, but they are not calls, so they refuse.

**Keyword splats land only where keyword arguments go.** As an array element Ruby reads them as a
hash, and before another argument they do not parse. A keyword hash that came from an array
(`[k: 1]`) is held to the same rule, so `[$A]` back into an array refuses too: rare, and the rule
stays one sentence rather than tracking where each splat came from.

**The check is static on the template, dynamic on the binding.** Each engine lists the slot of every
plain capture occurrence once per template; a site is refused when a capture bound to a splat has an
occurrence whose slot does not admit it. Only a site that writes is checked: one the template
leaves as it is writes nothing, and one inside a wider edit is deferred (D15, exit 4) and checked on
the rerun that reaches it. Checking every match refused 41 discourse files over inner sites that
would not have been written that pass. `*$A` runs are unchanged. A Python template cannot put a capture in an f-string
field at all (D133). A tuple element is a tuple element even inside a subscript (`d[$A, 1]`), which
writes `d[*xs, 1]`, valid only from Python 3.11; the same version question any template can raise.

**What this reverses.** Lane A's 20640f2 kept Python's `$A` off starred elements, which made
`f($A)` miss `f(*xs)` while Ruby's `$A` matched the Ruby twin -- one spelling, two meanings. The
hazard it closed (`g(h($A))` writing `g(h(*xs))`) is the case the owner chose to allow; every other
misplacement is now refused by the slot rule instead of by not matching. In Ruby, 0.7.0 applied
some misplacements that parse: `x = $A` wrote `x = *xs`, `[$A]` wrote `[k: 1]` or `[**h]`. Those
files are refused now; the rest were already refused, without a line, by template verification.

*Reverses if:* real rules routinely write a splat capture in a slot this refuses where the meaning
provably holds (an assignment that was itself `x = *xs`, say). Then the slot of origin joins the
rule -- "where it came from, or a call argument" -- never a per-case exception.

## D142 - A template is searched, reported and verified as a `.rb` file is

**Decided.** Amends D65, whose template pass ran only the rules that rewrite. A rule that only
reports skipped every template it parsed, and the template was counted as read, so `check` over
`<%= foo(1) %>` with a `match: foo($A)` rule reported the `.rb` sites, nothing in the view, and
exited as if the view were clean. A designator's `find` is the same pipeline, so a view's call to
the method was residue rather than a match.

**Findings.** A finding in a parsed template is the `.rb` row: line, column and bytes in the
template, text from the stitched Ruby without its comments, `review` from the rule. Its span maps
end to end (`Translated::place`), so a block opened in one tag and closed in another covers the HTML
between. `--diff` scopes it on those lines, as D105 scopes a template rewrite. A site a finding
showed you is not also residue, under the same condition as `.rb`: nothing in the template was
rewritten, so the offsets still agree.

**`find` searches a parsed template.** A bare pattern ran outside the rule pipeline and never
read a template at all: it text-searched every one and called it unparsed, a valid view included.
It now stitches and searches each ERB template with the pattern's own matcher, reports matches and
residue in template coordinates, scopes them by `--diff`, and keeps the text search for the
templates that do not stitch. It is a second reader of templates beside the rule pass because the
pattern path has no engine; both use `erb::translate` and `Translated::place`, so what a template
is and where a site in it sits are said once.

**A template rewrite passes D140's whole-file check.** The template pass planned and spliced
with no check at all, not even a reparse: `<%= foo(1) * 2 %>` under `rewrite: $A + 3` became
`<%= 1 + 3 * 2 %>` at exit 0, while the same line in a `.rb` file was refused. `rewrite::check`
runs as-is on the stitched program, the original parse against `apply` of the planned edits, before
`erb::splice`; its refusals are placed in template lines by `erb::refusal`, as plan refusals were.
Checking the stitched program rather than the template is sound only once the template is shown
to stitch back to it. The splice copies the same edits into the same fragment bytes, and an edit
across tags is refused by the splice, but an edit's *text* can hold tag syntax: `bar($X, "%>")`
ends its tag at the string, and a sigil written at a tag's start or a `-` at its end changes what
the tag is. So the spliced template is translated again and must read back as the program
`check` verified (`erb::reads_back`), or the file is refused; each of those drops delimiter text
from the Ruby, so the comparison sees it. It ignores blank lines and whitespace at line edges,
which is exactly what `translate`'s trimming changes when an edit empties a tag.

**Directives stay reported, never honoured.** D72's reasoning is unchanged by findings: stitching
discards the line structure node scoping depends on. So a template finding cannot be accepted where
it stands; the exception goes on the Ruby the view calls, as `docs/suppressing.md` already says. A
`check` gate meeting a finding it must accept in a view has that one road, which costs a refactor.
*Amended by D147:* an ERB directive is now honoured, scoped to a template line.

**What was not read is counted for every rule.** `templates_skipped` counted only under a rename,
because only a rename text-searched them. A template no rule could read is a blind spot for every
rule, so the count is unconditional; the text search still runs only where there are names to look
for, and the text report says which. ERB is told apart by extension: Haml, Slim and Liquid are not
fed to the ERB reader. A template with no tags is read whole, and one with a tag left open is not
read at all, rather than up to the open tag.

**Measured on discourse** (124 ERB templates), 0.7.0 against this change. `check all` reports the
same findings and changes; the shipped pack has no finding rule that matches in a view. A finding
rule `$R.html_safe` gives 52 findings in `.rb` both ways, plus 27 in views now, each at the right
template bytes. `find '$R.html_safe'` gives the same 27 view matches, and its text fallback drops
from 28 occurrences over 124 "unparsed" templates to 1 over 7. Those 7 are layouts calling `yield`
at the top level, which Prism rejects outside a method, so they were never read by any rule and
are now counted under every rule. `rewrite all --unsafe` writes byte-identical trees, three
templates among them, and the whole-file check refuses nothing.

**Amended: the stitched program is a method body.** ActionView's `Template#compile` puts a
template's Ruby between `def <name>(local_assigns, output_buffer, &_)` and `end`, and `erb::translate`
now does the same, without the parameters (they would make `local_assigns` a local where it is a
call today). That makes a top-level `yield` valid, as it is when Rails runs the template. The
wrapper sits outside every fragment, so no range touching it maps: a match, finding or edit that
reaches it is refused, never placed. The wrapper itself is never a match (`erb::is_wrapper`): a
`def` pattern is about the template's methods, and matching the wrapper refused every template
under a finding rule and blocked a definition rewrite on a view with no Ruby in it. Prism's `partial_script` option is the other way to the same
tree, but ruby-prism 1.9 does not expose options, and every reparse of the stitched program -- the
whole-file check among them -- would need it; tolerating the "Invalid yield" diagnostic alone fails
the same way. The wrap needs no caller to know. A stray `end` cannot close the wrapper and pass:
the wrapper's own `end` is then left over, and the template stays skipped. On discourse and
mastodon every ERB template that parsed before parses wrapped, the 9 skipped ones (7 and 2, every
error "Invalid yield") now parse, findings are unchanged, and `rewrite all --unsafe` writes the
same trees plus one hash-shorthand edit in a newly read layout. What `templates_skipped` still
counts there is Haml.

*The amendment reverses if:* a template that Rails renders fails to parse wrapped where it parsed bare, or the
matcher grows a rule that reads the enclosing method's name. Then the wrapper needs a shape no
pattern can confuse with the template's own Ruby.

*Reverses if:* a real codebase needs to accept findings in views often enough that moving the
exception onto Ruby is the wrong cost. Then directives in templates need a scoping rule that can be
stated in template lines, not a reuse of D72's.

## D143 - A pattern's `.` matches only `.`, and `&.` only `&.`, at every depth

**Decided.** Reverses D115's root exemption. `.` and `&.` are two operators wherever they appear,
the pattern root and a `contains:` sub-pattern's root included. A rule that means both is two
rules sharing an id, one per operator -- the mechanism `slop/swallowed-rescue` already uses for its
four spellings of a rescue. No new syntax. The call inside an operator assignment (`x&.size += 1`,
`||=`, `&&=`) is a call like any other; `matcher::call_operator` is the one reader of the operator,
for matching and for writing it.

**Why reverse D115.** Its root exemption was argued for rewrites ("the guard's scope is
unchanged"), and it held there. It did not hold for findings: a lint's description and `review:`
reason speak about the call, and `h&.fetch(k, nil)` is the readable spelling of `h&.[](k)`, not the
required-key mistake `h.fetch(k, nil)` can be. 21 of `fetch-nil-default`'s 37 findings were that,
and the rule could not leave them out because no predicate can ask "was that an ordinary dot"
(D115's own observation). The exemption also made `$H&.fetch` match `.fetch`: a pattern that spelled
`&.` was not honoured at the root.

**Renames keep their reach.** D115's measured objection was renames: a blanket narrowing dropped 14
of 15 `&.` call sites of one rails method. The designator expansion now gives every
explicit-receiver rule (`$R.name(*$A)`, `$R.name = $V`, `$R.$SEND(:name, ...)`) a `&.` twin whose
template writes `&.` back, so the expansion says what it reaches instead of relying on a matcher
exemption. A hand-written rename rule writes both, as `corpus/009-modern-syntax` now does.

**Two rules sharing an id can match one site.** `possible-n-plus-one`'s twins do, on a block that
reaches through both `o.a.b` and `o.c&.d`. A finding with the same rule id and the same byte range as
one already reported is one finding, not two; the engine skips the repeat.

**Corpus movement, `check all --unsafe` over discourse, mastodon and rails:**

| rule | lost | assessment |
|---|---|---|
| `performance/pluck` | 23 (16, 7, 0) | `x&.map(&:col)`. At least 19 are split strings, params and id arrays; at most 4 could be relations (`topic.tags&.map(&:name)`). `&.` says the receiver may be nil, and a relation never is. Not twinned. |
| `performance/possible-n-plus-one` | 37 before twins, 3 after (2, 1, 0) | The twin (`$X.$ASSOC&.$FIELD` in `contains:`) restores the per-element association loads (`draft.topic&.category_id`). The three still lost are `xs&.split(...)&.map { \|s\| s.strip.downcase }`, string coercions the rule's header already names as false. The iterator itself is not twinned. |
| `performance/string-replacement` | 0 | Twinned anyway: `s&.gsub("-", "_")` to `s&.tr("-", "_")` is the same safe rewrite, and its fixture pinned it. |
| every other shipped rule | 0 | |

*Reverses if:* rules routinely need both operators and the twin count grows past a handful. Then
"either" earns a spelling of its own, which today would be a new concept serving three rules.

## D144 - No negative scope yet; test files stay with the caller

**Decided.** `scope:` gains no `not_inside:`, and rules gain no path key. Both were proposed to bring
back `slop/rescue-nil`, and measured first.

**Test files are a path concern, and paths belong to the caller.** A rule constrains the tree, never
the path (the rspec family already says so), and where tests live is a project convention --
`spec/`, `test/`, rails' per-component `*/test/`, `*_test.rb`. A rule-level filter would be a guess
at those conventions or a glob list every rule copies; `rwr check slop app/ lib/` already says it
exactly. On discourse, mastodon and rails that scoping removes 125 of `x rescue nil`'s 151 findings.

**`not_inside: ensure` would remove 2 of the remaining 26** (both in one `ensure` in
`File.atomic_write`). The other 24 are deliberate parse-or-nil, coercion and cleanup, 0 real on a
full hand-check, so the rule stays dropped -- and a scope key with no rule using it is a concept
with no consumer.

*Reverses if:* a rule worth shipping is held back by findings in a syntactic context it cannot
leave out. Then `scope: { not_inside: <clause> }`, a closed set of clause names starting with
`ensure`, refused for anything else so it is never read as a class name beside `inside:`.

## D145 - A pattern is read as a fragment of a method body, so `yield` is Ruby

**Decided.** `prepare` accepts a pattern or template whose only Prism diagnostic is "Invalid
yield"; any other diagnostic still refuses it. `prepare::syntax_errors` is the one filter, used by
every check of a pattern's validity.

**Why tolerate rather than wrap.** Prism emits that error after building the `yield` node and
leaves the tree untouched (`parse_yield`, which its `partial_script` option skips for the same
reason), so the tree it returns is the tree inside a method, pinned by
`a_top_level_yield_is_reported_but_built_whole`. Wrapping the pattern in a `def`, as D142's
amendment does for templates, would put synthetic text in `Prepared::source`, which is reparsed and
read by `pattern_root` in many places, and would refuse `class` and constant-write patterns a method
cannot hold. Tolerating adds no text, so no match can bind to any. The written file is not
tolerated: `rewrite::check` reparses it as it is, so a template's `yield` outside any method is
refused there.

**Measured on discourse.** `find 'yield(*$A)'` matches 402 lines; `rg -w yield` over Ruby files
gives 401. 387 agree. rwr alone finds 15 in the 7 yielding layouts, which `rg -t ruby` does not
search; `rg` alone finds 14 that are not the keyword: 5 comments, 7 `.yield` calls on a Fiber or
an Enumerator yielder, one `def yield`, and one JavaScript `yield` in a heredoc.

*Reverses if:* ruby-prism exposes parse options. Then `partial_script` says the same thing without
matching a message string.

## D146 - Every thread gets a 256 MiB stack; no file-size cap

**Decided.** `main` builds the global rayon pool with `rwr::STACK` (256 MiB) stacks and runs
`cli::run` on a thread of the same size. The per-site Python pools from D133 are gone: they ran
the same work on the same stack, so the global pool covers them.

**Why.** Prism, ruff and rwr's own walks recurse with the source's nesting, and an overflow aborts
the process -- no report, no exit code worth reading. 0.7.0 ran Ruby on default stacks: a
release build overflowed a 2 MiB worker at 1,000 nested parentheses, and the 8 MiB main thread
(which takes a single-file run) at 5,000; a debug build at under 1,000. Prism itself accepts
10,000 levels and reports deeper files as unparsed. The stack is virtual memory, committed only
as a deep file touches it: peak RSS on a copy of mastodon was unchanged within noise (`find`
11.2-11.8 MB before, 11.1-11.7 after; `check all` 66.7-67.5 MB before, 67.3-68.4 after; five
runs each). Pinned by the `*_survives_deep_nesting` e2e tests, which run one file (the calling
thread) and a directory (the workers).

**The remaining limit.** One expression with enough terms still overflows, because a
left-associative chain is a tree as deep as it is long. Measured on a release build, one file:
a `x + x + ...` chain of 220,000 terms is found and rewritten, 240,000 aborts in rwr's pattern
walk (Prism's own teardown overflows an 8 MiB stack below 200,000, so it would be next). Python
took 240,000. Documented in the public limits section rather than capped: a size cap refuses
large ordinary files to catch a shape it cannot see, and the depth that matters is only known
after parsing.

**Not fixed: `&&` is quadratic in Prism.** Each `&&`/`||`/`and` node checks its left operand is a
value expression by walking the left spine (`pm_check_value_expression`), so a chain of n costs
n². Pure Prism 1.9.0 parse: 10,000 -> 0.13 s, 40,000 -> 2.2 s, 160,000 -> 33 s. An upstream
report, not a workaround here.

*Reverses if:* a user's real file overflows at 256 MiB. Then the walks that recurse go iterative,
starting with the one that overflowed; a bigger stack only moves the line.

## D147 - In ERB, a directive covers a template line

**Decided.** Amends D72 (a directive in a template is reported, never honoured) and D142
(directives stay reported). Since D142 a template carries findings, and a legitimate one had no
way to be accepted where it stands.

**The rule, in template terms:** a directive in an ERB comment covers findings of the rules it
names that start on its own line when the line holds anything else, and otherwise on the next line
of code. The carrier is a `<%# %>` comment tag or a Ruby comment inside a tag (`<%-# %>` is one: a trim tag whose code is a comment). "Anything else" is
HTML or Ruby; tag delimiters and comments are nothing, so `<% # rwr:ignore x` above the Ruby it
introduces leads, and `<div><%# rwr:ignore x %>` keeps to the `<div>` line. Lines holding only
comments are skipped and a blank line ends the search, which is D72's attachment, read off the
template rather than the stitched program. A comment tag running over several lines is read on its
marker's line, so prose after it is not a list of rule ids.

**Lines, not statements.** D72's objection stands for nodes: stitching puts tags six lines of HTML
apart on adjacent lines, and the widest statement on a stitched line is not something the author
can see. A template line is exactly what the author sees, and what rwr reports a finding on. The
cost is that a directive above `<% widgets.each do |w| %>` covers that line and not the block; the
finding inside is still reported and the directive reported stale, so the miss is loud.

**The trailing/leading split is not optional.** "Its own line or the next" unconditionally would let
`<%= a.html_safe %> <%# rwr:ignore x %>` also accept a finding on the line below, which its author
never pointed at -- the silent over-reach a suppression may not have.

**Everything else is D72's.** Rule ids are mandatory (a bare one is malformed), unused directives
are stale, an id the run lacks is unknown, a `--diff` scope bounds the audit, `rewrite` honours
exactly what `check` does, and nothing touches residue. A template directive accepting part of a
rename refuses the run as a `.rb` one does (D110); the template pass now runs before that decision
and before any write, so the refusal sees it. A template refused for any other reason joins D120's declined
list the same way, which it never did: the `.rb` side was renamed and the view kept the old call. Directives are read once from the template as
written, and a later rule's offsets map back through the earlier rules' template edits.

**Haml, Slim, an ERB template that does not stitch, and a marker outside an ERB comment** (an HTML
comment, rendered text) stay report-only under `template_directives`: rwr raises no findings in a
template it does not parse, so there is nothing for a directive there to accept, and an HTML
comment is rendered to the page rather than addressed to rwr.

**Measured on discourse** (124 ERB templates, none with a directive): `check all` and `check` of a
`$R.html_safe` finding rule report the same findings, suppressions and template directives before
and after.

*Reverses if:* authors routinely want a directive to reach a whole block in a view -- the evidence
would be stale reports on directives above `<% ... do %>` lines. Then the unit would be the tag
pair, stated in template terms, not D72's stitched statement.

## D148 - A pattern is a fragment of a block body, so `next`, `break` and `redo` are Ruby too

**Decided.** Amends D145. `prepare::syntax_errors` also tolerates "Invalid next", "Invalid break"
and "Invalid redo", so `next nil` -> `next`, the twin of `style/return-nil`, can be written.

**Same evidence as D145.** Prism builds the node first and only then checks its context
(`parse_block_exit`, skipped under `partial_script`); a block exit outside a block or loop is
queued and reported by `flush_block_exits`, which adds a diagnostic and touches no tree. Pinned by
`a_top_level_block_exit_is_reported_but_built_whole`. All three are one Prism error,
`PM_ERR_INVALID_BLOCK_EXIT`. `retry` is a different one and stays refused.

**The written file is not tolerated**, as for `yield`: `rewrite::check` reparses it, so a template
that writes `next` outside any block or loop is refused, exit 5.

*Reverses if:* as D145.

## D149 - An attr rename carries its instance variable, or refuses

**Decided.** Amends D125: the macro is the key for the instance variable as it is for the writer.

`attr_accessor :size` renamed to `:dimension` moved the symbol and left `@size`, so `dimension` read
`@dimension`, which nothing set, and `dimension=` wrote a variable nothing read -- at exit 0, with
nothing reported. Released in 0.7.0; reproduced on discourse by `TimeSniffer::Parser#offset -r
position`, which left `@offset = 0`. `attr_reader` and `attr_writer` do the same.

**Measured before choosing.** Refusing every attr rename whose variable is mentioned was the simple
alternative. On attr names whose own file mentions the variable -- a lower bound, since subclasses
are not counted -- that refuses 86% of attr renames on discourse (1,207 of 1,406), 74% on mastodon
(198 of 267) and 85% on rails (1,528 of 1,802); for `attr_reader` alone, 98-100%. A rule that vetoes
almost every case is not a rule, so the variable moves.

**The rule, in one sentence:** where the rename moves an `attr_*` declaring `name`, it moves every
`@name` it can prove is the variable of an instance it covers, and refuses where it can prove it can
neither move one nor leave it.

- **Gated on the macro, as D125 is.** The rules ride on `Scope::backing` and the matcher asks
  `Hierarchy::backs`: an `attr_*` for `name` in the anchor, a descendant, or a module only they
  include -- the places the macro rules reach. A hand-written `def size; @size; end` names its
  variable by convention only, so renaming it moves no variable, and none is reported.
- **"Of an instance" is lexical**, `matcher::SelfIs`: an instance method of a covered class, and
  the blocks inside it. A class body's or class method's `@name` is the class object's variable,
  a different one, and is left without comment. A block in a class body (`before_save { }`,
  `define_method`, `scope -> { }`) or under `instance_eval`, `class_eval`, `Class.new` and kin may
  run with another `self`, so its `@name` is `instance_variable` residue. A DSL that
  `instance_exec`s a block handed to it inside a method is not visible; a block is taken to keep
  `self`, as Ruby blocks do.
- **Reads, writes and the thirteen operator assignments** are one rule each; `defined?(@size)`
  holds a read and moves with it. The write shapes edit `name_loc` alone, so alignment survives.
- **Refused, exit 5, nothing written** (`engine::ivar_conflict`): `@dimension` already a variable of
  a covered instance, from any file, since the two would merge; `@size` as a multiple-assignment or
  `rescue =>` target, which no template can rewrite; and `@size` in an ancestor, or a module included
  beyond the rename, whose methods run on instances the rename does not cover. That last is D123's
  shared-module argument applied to the variable: moving it renames other classes' state, leaving it
  splits this one's.
- **Reported, not rewritten:** `instance_variable_get(:@size)` and `"@size"`, as `symbol` and
  `string`, the way D85 treats a literal name handed to a dispatcher.
- **Not reported:** a template's `@size`, which is its controller's or component's, and any
  `@size` outside the covered classes. The variable's residue comes from the engine for the read
  rule alone, not from `residue::anchors`, so a bare `find '@size'` and the template passes stay
  as they were.

**The hierarchy walks up as well as down for this.** A grandparent's file need not name the anchor,
so the walk down never parses it, and the guard answered "no ancestor uses `@size`" without having
looked -- D124's failure, upward. When an `attr_*` the walk saw declares a renamed name, it follows
the anchor's superclass chain and keeps only the ancestors' own facts, so a sibling parsed on the
way changes no other answer. Measured on discourse: `TimeSniffer::Parser#offset` parses 140 files
either way; `User#username`, whose tree declares an `attr_*` of that name, goes from 2,637 to 5,080
parses, because the walk up to `ActiveRecord::Base` looks for files naming `Base`.

**On real code.** `rewrite all --unsafe` writes byte-identical trees and reports on discourse and
mastodon before and after: the pack has no designator, and nothing else changed. Nine real attr
renames on the two (`TimeSniffer::Parser#offset`, `AdminConfirmation#token`,
`DistributedMutex#validity`, `Guardian#request`, `Admin::SystemCheck::BaseCheck#current_user`,
`StatusFinder#url`, `Admin::Metrics::Dimension::BaseDimension#loaded`,
`UnblockDomainService#domain_block`, `FetchResourceService#response_code`) each gained their 1 to 5
ivar sites, with no refusal and no `instance_variable` residue; spec files' own `@token` stays,
having no class. One report grew: `StatusFinder#url` lists a spec's
`instance_variable_get(:@url)` on an unrelated object, because a symbol handed to a call is a reach
wherever it sits.

*Reverses if:* rwr gains a way to see what `self` a block runs with, at which point the
class-body-block residue becomes renames -- or attr renames turn out to hit the refusals often
enough on real code that a per-site report serves better than a whole-run refusal.

*Amended: a module's `attr_*` reaches the classes that include it.* `Sizeable#size` moved the
module's `@size` and left an includer's, so `Widget.new(3).dimension` was nil at exit 0. The rename
does not follow a module into its includers -- their call sites are already `call` residue -- so an
includer's `@size`, or a subclass's, is refused as neither movable nor leavable, and its
`@dimension` as a merge (`Hierarchy::includes`). For such a rename only, the walk down also learns a
root module's includers, so a subclass whose file names only the includer is seen.

*Amended: a rename no `attr_*` can spell is refused at the macro.* `-r 'big?'` wrote `attr_accessor
:big?` (NameError at load) and, having no `@big?` to write, skipped the variable without a word.
The macro rules carry the rename (`Constraint::renames_attr`), and a macro whose new name does not
end in an identifier character refuses the rename (exit 5) the way a half-moved operator assignment
does. A `def` renamed to `big?` is unaffected; refusing at load would have vetoed it.

*Amended: a `class << self` `attr_*` refuses rather than carry the class's variable.* `Widget.size`
moved the macro and left the class-level `@size` its accessor reads, at exit 0. The hierarchy now
records those macros (`Hierarchy::backs_singleton`), and `engine::class_ivar_conflict` refuses the
rename where the class or a descendant uses `@size` or `@dimension` anywhere but an instance method
-- class-body blocks included, since their `self` is unknown. Moving it is not attempted: each
subclass's class object holds its own copy, and nothing yet places those.

*Amended: a `Class.new(Widget) do` block outside the covered classes refuses.* Its `def` has no class
keyword, so `enclosing_class` was None and its `@size` was dropped without a word -- not the residue
the rule above promises, which `residue::scoped_to` keeps only inside a covered class. `ivar_conflict`
now reads the block's superclass argument as the class it sits in: its `@dimension` refuses as a
merge, and its `@size`, which nothing would report, refuses as neither movable nor leavable. Inside a
covered class body the block is still residue.

*Amended: the new name collides when it is named, not only written.* `instance_variable_set(:@dimension,
1)` in a covered class merged with the renamed variable at exit 0, because the merge check read
variable nodes alone. A symbol or string literal that is exactly `@dimension`, where a written one
would collide, now refuses the same way. The old name's literals stay `symbol`/`string` residue.

*Amended: the guard fails closed (`engine::unplaced_ivar`).* Three rounds of patches each found a
neighbouring shape (a module that includes the anchor, `extend`, an includer's base class,
`send(:include)`, `class_eval` from outside, reflection in `class << self`) where `@size` was
classified "another object's, leave it" when it was not. Each was an allow-list missing one entry.
The guard turns it round. **For a module's or a `class << self` `attr_*`: an `@old` or `@new`, or
a literal `:@old`/`"@new"`, that the rename neither moves nor reports is left only where the
hierarchy shows that no object running that code carries the anchor's variable; anywhere else the
rename refuses (exit 5).** "Running that code" is read from `self`: an instance method's class, a
class body's or class method's class object, a block's receiver when it is a named class
(`Widget.class_eval`, `Widget.send(:define_method)`), otherwise the code around the block, and
the receiver for a literal handed to a call. A rebinding call on anything else (`obj.instance_eval`,
`Class.new do`) has no `self` to check, so it refuses. "Carries" follows `include`, `extend`,
`include` in `class << self`, `extend self`/`module_function`, `send(:include, ...)`, a top-level
`include` (into Object), inheritance both ways, and a module mixed into any of those, at any depth.
The hierarchy walk follows the same links to find the files, and walks up from every carrier. A
mixin whose short name more than one known constant could mean counts as all of them: the lexical
lookup is a guess, and `class Admin::Widget; include Sizeable` is the case where it guessed wrong.
A class anchor keeps the rules above, plus a block sent to a class in its line from outside it.

The one assumption: a block that is not a rebinding call keeps the `self` of the code around it, so
a DSL block in an unrelated class (`scope -> { @guardian }`, `advanced_filter { }`, an RSpec
`before { }`) is that class's. Treating those as unknown refused `ReviewableActionBuilder#guardian`
on discourse over four such blocks in unrelated classes. Measured with `check` on discourse and
mastodon, before and after: `TimeSniffer::Parser#offset`, `AdminConfirmation#token`,
`DistributedMutex#validity`, `Guardian#request`, `HasCustomFields#preloaded_custom_fields`,
`HasErrors#forbidden`, `ReviewableActionBuilder#guardian` and `#actions`,
`Scheduler::Deferrable#async`, `StatusFinder#url`, `UnblockDomainService#domain_block`,
`FetchResourceService#response_code` and `BaseDimension#loaded` move the same sites with the same
residue and no refusal; `GlobalSetting.provider` and `PostActionType.flag_settings` refuse on the
class-level variable as before. Known false refusal: a nested `module Admin; class Widget; include
Sizeable` whose `Admin::Sizeable` really is the one meant, when a top-level `Sizeable` is renamed.

## D150 - `prefix:` reads a string literal's value, or does not match

**Decided.** A predicate for policy rules about string targets -- `mock.patch("our_pkg.x")`,
`stub_const("OurPkg::Thing")`, `require "our_pkg/x"` -- in Ruby and Python, one key, one meaning.

**The rule, in one sentence:** the capture matches when it is a string literal without interpolation
whose value starts with one of the listed strings.

- **Value, not spelling.** Escapes are decoded (`"our\x5Fpkg"` is `our_pkg`; a raw or single-quoted
  `\x5F` is not), and adjacent literals are joined. Both are what the program sees, and the source
  spelling is not a thing a rule author means.
- **Joining `"a" "b"` is not an exception to the sentence.** Neither half interpolates, Python's
  grammar calls it one literal, and long dotted targets are exactly what gets wrapped that way. It was
  first excluded, for parity with `is: string`, which reads Prism's node kind; the corpus reversed that:
  django's one concatenated target and 2 of sqlalchemy's 15 would have gone missing. `prefix:` asks a
  value question, `is:` a node-kind one, so they may differ.
- **Interpolation, f-strings, symbols, bytes and variables do not match.** A non-match is the
  conservative direction for a narrowing predicate: it costs a finding, never a wrong edit. A
  statically knowable prefix inside an interpolated string (`"our_pkg.#{x}"`) is also a non-match --
  judging "the part before the first hole" is a second rule to explain. `-e` names the miss as "not a
  string literal without interpolation", distinct from a value that starts wrong.
- **No `prefix_not:`.** `name_not:` and `type_not:` each answered a real rule; nothing asks for this
  one yet, and it would reopen the question `type_not:` had to settle -- whether a capture the
  predicate cannot read passes an exclusion.
- **Refused at load, like `value:`:** an empty list, a capture that binds only a name (`$M` in
  `$R.$M`) or a run, and `prefix:` beside `value:` (which already says what the capture is). The
  binding check is shared with `value:` in each language.

**Measured, with the copyable `mock.patch` template** (`$M.patch($T, *$A)` and `patch($T, *$A)`):
django 246, sqlalchemy 15, isort 19 -- each the package's own name. A sample of every twentieth
django finding and all of sqlalchemy's were real patches of the package's own modules; `$M` covered
`mock`, `unittest.mock` and `mocker`, and `client.patch("/...")` HTTP calls never matched. On
discourse, `require $P` with `prefix: [discourse_dev/, migration/]` found 48, equal to `rg`'s count.
That volume is why the template is documented, not shipped: it is policy, not slop.

**Amended: lists that cannot narrow.** Also refused at load, in both languages: `prefix:` beside
`name:` (a name is never a string literal, so the rule matches nothing), an empty-string entry
(every string starts with it, so the key says nothing), and an entry listed twice, as `value:`
refuses one. The checks are one function, `rule::prefix_list`, shared by both languages.
`type:`, `type_not:` and an `is:` other than `string` are refused beside `prefix:` for the same
reason as `name:`: `type:` never resolves a literal, `type_not:` needs a resolved type to pass, and
the other `is:` kinds are never string literals, so each such rule would match nothing.

*Reverses if:* rules turn up that need a prefix inside interpolated strings, or a suffix/contains
form, often enough to justify a general string-matching predicate instead.

## D151 - Python statement patterns: one simple statement first; compound statements wait for a consumer

**Decided.** A Python pattern or template may be one *simple*
statement -- `return`, `raise`, `assert`, `del`, an assignment, an import, an expression statement
-- as well as an expression. Compound statements (`try`, `if`, `with`, `for`, `while`, `def`,
`class`, `match`) and sequences of statements stay refused. Their semantics are fixed here, so the
day a consumer earns them nothing has to be argued again, but they are not built: the request
that motivated this, a port of `slop/swallowed-rescue`, measured at zero real findings.

**Measured.** CPython 3.15's `ast` over every checkout in `~/code/lib/python`: 5,231 files (4
unparsed), 534,212 statements, 3,420 `try`s. "Broad" means `except:`, `except Exception` or
`except BaseException`, with or without `as e`; a "nothing" body is `pass`, `return`,
`return None` or `$V = None`.

| shape | total | in tests | django | sqlalchemy | pytest | rest |
|---|---|---|---|---|---|---|
| the port: `try:` one no-arg `$R.$M()` (bare, `return`ed or assigned), one broad handler, nothing body, no `else`/`finally`, cleanup names left out | 2 | 2 | 0 | 0 | 0 | 2 |
| the same with cleanup names (`close`, `rollback` ...) kept | 6 | 4 | 2 | 2 | 0 | 2 |
| the same with subset clause matching (other handlers, `else`, `finally` allowed) | 3 | 2 | 0 | 0 | 0 | 3 |
| the same with arguments allowed (the Ruby rule's first draft) | 12 | 6 | 3 | 3 | 2 | 4 |
| any `try` body, one broad handler, nothing body | 36 | 9 | 10 | 10 | 4 | 12 |
| a broad handler whose body is `pass`, any `try` (`rg` agrees: 33) | 32 | 8 | 8 | 10 | 7 | 7 |
| `if $X is not None: return $X` | 67 | 1 | 25 | 14 | 15 | 13 |
| `with open(...)` | 228 | 161 | 155 | 8 | 30 | 35 |
| `for` / `if c: return True` then `return False` (two statements) | 20 | 5 | 5 | 11 | 1 | 3 |
| `if c: return True` / `else: return False` | 5 | 1 | 1 | 4 | 0 | 0 |
| explicit `return None` | 934 | 93 | 344 | 290 | 129 | 171 |
| `$V = $V + $N` | 28 | 9 | 6 | 21 | 1 | 0 |
| expression statement `self.assertEqual`-family or sqlalchemy's `eq_`/`is_`/`ne_` | 36,881 | | 26,451 | 7,172 | 2 | 3,256 |

**The swallowed-call port is not built.** Its two hits are one isort test calling setuptools'
`command.run()` under `except BaseException: pass`, catching `SystemExit` on purpose: 0 real of 2.
The four that keeping cleanup names adds are `close()` and `rollback()`, one with a comment saying
why (`sqlalchemy/pool/impl.py`), which is the Ruby rule's exclusion confirmed. Subset matching adds
flask-restful's `adapter.match()`, whose bare `except: pass` is commented "Werkzeug throws other kinds
of exceptions, such as Redirect". Every widened hit read was deliberate, and most say so in a
comment. The Ruby rule earned its place on one pasted typo (`file.unlind`, five sites) in a real
app; nothing here plays that part. And the family is not unclaimed: ruff ships `S110`, `SIM105` and
`BLE001`, and pytest's own config selects bandit and blind-except, then ignores `S110` and `BLE001`
by name. A mature codebase has already said this shape is noise to it. The earlier note of "3 hits
across 7 libraries, all in tests" reproduces as 2 with exact clauses (both tests) or 3 with subset
clauses (the third is flask-restful's library code).

**Def renames are not a statement-pattern consumer.** Ruby's rename is a designator expanded into
rules (`def {name}(*$P); $B; end`, D121), so it looks like one. It does not carry over. `*$P` in a
Python parameter list is Python's own `*args`, so no pattern can spell "any parameters", and an
exact `def` pattern would also have to say decorators, annotations, defaults and type parameters. A
Python rename edits identifier ranges: the definition's name and the references the resolver binds
to it. That is D132's interface (byte ranges out of the resolver), and it needs no statement
pattern and no statement template.

**What is built, and why a smaller version is still worth building.** One simple statement. It adds
no concept: Ruby already takes `return nil` as a pattern, and a user who meets Python's refusal
learns an asymmetry, not a capability. The consumer with mass is the *template*: migrating a
codebase's own helpers into statements, `eq_($A, $B)` -> `assert $A == $B` for sqlalchemy's
testing helper (6,550 `eq_` statements in these corpora), which no stock linter knows about (ruff's `PT009` covers unittest's own methods), and
module moves (`from a.b import X` -> `from a.c import X`). The Ruby pack's statement rules do *not*
port, which is worth saying because they look like the obvious first users: an explicit `return
None` is PEP 8's spelling when a function returns a value elsewhere (934 of them), and
`x = x + n` -> `x += n` mutates a list in place where the original rebinds it, so the two differ
whenever the list is aliased.

**Grammar.** A pattern is tried as an expression first, so every pattern that works today means what
it did. Otherwise it is parsed as a module and must be exactly one simple statement. More than one
statement, or a compound statement, is refused with a message naming which. In YAML a long statement
is a `match: |` block. YAML strips the block's indentation, so the statement begins at column 0;
leading and trailing blank lines are ignored. A pattern is read as a fragment of a function body
inside a loop: ruff builds `return`, `break`, `continue` and `nonlocal` at module level without
complaint, as `ast.parse` does and as D145/D148 have Ruby do. A premise test pins that. Placeholders
work where they work in expressions, and in an assignment's targets. A placeholder inside an
`import`, `global`, `nonlocal` or `type` statement is refused by D133's counting guard, naming the
statement. Those match only when written out literally, compared with `ComparableStmt`. A pattern
of one statement matches every statement of that kind at every depth: module, class and function
bodies, and every clause body. Nested matches are all reported by `find` and outermost-only for
`rewrite` (D15).

**Alternatives are rules sharing an id**, the D143 mechanism `slop/swallowed-rescue` uses for its
four rescue spellings, with `where: { name: [...] }` for a class name. No new construct. For the
record, the deferred port shows the cost: 3 handler spellings (`except:`, `except $C:`, `except $C
as $E:`) by 4 nothing-bodies by 3 try bodies is 36 rules. That is past D143's "a handful", so the
compound version, when it comes, must decide on an alternation spelling in its own record rather
than ship 36 twins.

**Matching, in one sentence:** a statement pattern matches a statement of the same kind whose every
field matches exactly -- for a compound statement, the same handlers in the same order, the same
presence of `else` and `finally`, and the same number of statements in each body -- except that a
body written as one lone metavariable matches the whole body, empty or not. That is Ruby's rule,
checked rather than assumed: `begin; $R.$M; rescue; nil; end` does not match a `begin` that adds an
`else`, an `ensure` or a second `rescue`. A placeholder in a body of several statements stands for one
statement (`def $M; $X; $Y; end` misses a three-statement method), and a lone one binds the body
(D73, D121). Exact rather than subset is the refuse-rather-than-guess answer, because a `finally`
or a second handler changes what the swallow means. A subset match would report a site whose
meaning the pattern never described. There are no sequence metavariables in a body: `*$B` is not a
statement in Python, nor in Ruby.

**Rewrite.** A template may be an expression, as today, or one simple statement. A statement
template is written only where the site is a statement: always for a statement pattern, and for an
expression pattern only where the match is the entire value of an expression statement. Anywhere
else (`x = eq_(a, b)`) the site is refused, exit 5. The finding stands, and nothing is dropped.
Refused at load: a compound template, a template of several statements, a template writing
`global` or `nonlocal`, and deletion. Deletion needs a `pass` where the statement was alone in its
block; D132 measured that it holds, and it gets its own record. The splice range is the statement's
own ruff range, first token to last. That excludes a trailing comment, a `;` and its siblings, and
the newline, so `a = 1; b = None  # note` keeps everything but the one statement. A simple
statement is one logical line, so the only lines a multi-line template adds are inside brackets
or strings, and D135's string-aware re-indenter already handles exactly those. A comment inside a
bracketed multi-line statement follows D135: refused unless a written-back capture holds it.
Verification is D135's two checks with a statement variant: the rendering must parse as one
statement matching its template, captures AST-equal, and the module must reread as the original
with that statement replaced, compared with `ComparableStmt`.

**`scope.rs` grows, because verification cannot see this class.** `ast.parse` and ruff both accept
`return` outside a function and `break`/`continue` outside a loop; only `compile()` refuses them.
So a written `return` that lands in a module or class body, and a written `break`/`continue` with
no loop body before the nearest `def`/`class` (a loop's `else` is not its body), are each refused
with CPython's message. A written `return <value>` in an async generator was already caught.
`async for`/`async with` need no check: they are compound, so no template writes one.

**Everything else is unchanged, and each was checked.** `# rwr:ignore`: a statement finding starts
where its statement does, and `suppress::Units` already offers every statement (D134). Residue:
still under `not_computed`, as D135 has it. **Open:** a module move will want dotted paths in
strings (`mock.patch("a.b.X")`) reported, and that is its own record. A compound statement is
refused even when it holds no placeholder: `ComparableStmt` would match it for free, but it is a
second concept with no consumer. `lang:`: unchanged. An inline
statement pattern now searches Python where D136 counted it under `not_searched`, so `rwr 'return
nil'` searches the `.py` files and finds nothing, which is the truer account; the e2e tests pinning
the old entry change in the same commit. Prefilter: none, per D133, so nothing restates the matcher.

**On real code.** `rwr rewrite 'eq_($A, $B)' -r 'assert $A == $B'` over a copy of sqlalchemy's
`test/` rewrote 5,483 sites in 139 files, and every changed file compiles under CPython 3.15. It
refused 11 files: 9 for a comment inside a match that no capture writes back, and 2 where the call
is a lambda's body (`lambda: eq_(h1.hoho, hohoval)`), which no statement can replace.

**Ruby parity.**

| | Ruby | Python, this record |
|---|---|---|
| one statement as a pattern | yes, any (a statement is an expression to Prism) | simple only; compound deferred |
| several statements | refused ("a single expression") | refused |
| clause set | exact (probed) | exact, when built |
| placeholder in a body | one statement; a lone one binds the body, empty included | same, when built |
| sequence metavariable in a body | none (`*$B` is not Ruby) | none |
| alternatives | rules sharing an id, `where:` | same |
| statement template | any | simple, at a statement site |

The one difference is compound statements, and it is justified by evidence, not by semantics.
Their only consumer measured at zero, and their rewrite carries the indentation hazard D132 gated
on. Ruby's bodies are keyword-delimited and rewritten by structural diff, so Ruby never had that
hazard.

**Deferred, each with what brings it back:** compound statements (a rule whose real findings on
the corpora are counted, not a fixture), together with an alternation spelling if the twins pass a
handful; statement sequences and `*$B` in bodies; deletion; placeholders in `import`/`global`/
`nonlocal`/`type`; statement templates at sites that are not statements.

**Amended: the compiler's other refusals.** `scope.rs` covered the jumps and `yield`/`await`;
statement templates reach more that ruff parses and `compile()` refuses: a late or unknown
`from __future__` import (including an untouched one an edit makes late), `import *` below module
level, an annotated `global`/`nonlocal` name, a write to `__debug__`, a repeated keyword argument
(expression templates too), and `return`/`break`/`continue` leaving an `except*` handler.
`except*` joins `scope.rs`. The rest come from ruff's `SemanticSyntaxChecker`, run over the
rewritten module by `python::semantic`, which supplies the scope facts the checker leaves to its
caller and keeps only the kinds whose facts it supplies exactly, each mapped to CPython's message.
An error counts when it lies in an edit, or outside every edit where the original had no such
error at that place -- the original's own errors are not this rewrite's to refuse. Measured on
copies of django and sqlalchemy, with rewrites that touch every `return`, assignment, one-argument
call and `os` import: no refusal the release build did not make. The checker also covers what
`scope.rs` hand-codes, but replacing it is a refactor, not a fix, and its async/loop context would
need rebuilding to the same precision; both run.

**Amended: the checker fails closed.** Keeping only the kinds on a list let every other kind
through: a walrus in a class-body comprehension or a comprehension iterable, a walrus rebinding an
iteration variable, a name used or assigned before its `global` or `nonlocal`, a `nonlocal` whose
binding an edit removed, a walrus in an annotation, and a `lazy` import in a function. Each was
written with exit 0. Now **every kind the checker reports refuses the file**, with CPython's message
where one is mapped and ruff's otherwise. The walk supplies the facts those kinds need:

- whether a comprehension sits in a class body without a lambda in between;
- each function's bindings and parameters, for `nonlocal`;
- the scopes a `global` or `nonlocal` does not reach (lambda bodies, comprehensions past their first
  iterable, annotations, type parameters);
- the `lazy`-import context.

A keyword argument named `__debug__`, which ruff does not check, is reported with the same kind. The
exceptions are excluded by name: `yield`, `await` or `return` outside a function, `yield from` in an
async function, `break`/`continue` outside a loop, and an async comprehension inside a sync one. The
walk answers their function, async, loop and comprehension questions permissively, so a report of
one is not evidence; `scope.rs` decides them. `scope.rs` now also refuses the one of these it had
left alone: a written `await` that makes a list, set or dict comprehension asynchronous with no
`async def` around it, through comprehensions only (a generator expression may be asynchronous
anywhere).

Measured against 79401f4 on copies of django, sqlalchemy and pytest. Eleven broad rewrites gave
identical refused lists: `self.assertEqual`, `eq_`, `not $X`, `$A * $B`, `return $X`, `$V = $X`,
two import moves, `import os as os`, `$F(*[$A])` and `getattr`. A walrus rule, `len($X)` ->
`(_n := len($X))`, refused 19 more files (12, 5 and 2). Each one is a walrus in a comprehension
iterable, and the old binary's output for each fails `compile()` with that message. The walrus rule's
659 written files all compile.

*Reverses if:* a compound-statement rule turns up real findings on real code (django, sqlalchemy,
pytest, or a user's tree), at which point compound statements are built to the matching sentence
above; or simple-statement templates go unused a cycle after shipping, in which case the cut was
not small enough and they come out.

## D152 - `scope: { last_link: }` says whether anything is called on the match

**Decided.** Adds one `scope:` key; Ruby and Python.

**The rule, in one sentence: `last_link: true` means nothing is called on the match -- no `.`,
`&.` or `[` follows it; `false` means something is.**

A pattern matches an expression wherever it occurs, including as the receiver of a further call.
That is right for most rules, and wrong for one class: a rewrite that deletes a link, or changes
what a call returns, means something else when another call follows. WebMock's `to_return` is the
case that forced it: `stub.to_return(status: 200)` can go, and the same text inside
`stub.to_return(status: 200).then.to_return(status: 500)` is the first of two responses.

**Where it lives.** `scope:`, because it is a fact about where the match sits, not about a
capture, and `scope:` already holds the other two (`inside:`, `singleton:`). Not new pattern syntax:
a pattern says what the match *is*, and a sigil for "and nothing after" would be the first piece of
pattern syntax that constrains outside the match. A boolean, so `false` (something *is* called on
it) is the inverse for free, which a finding for the chained case wants.

**What counts as a link.** A call written with `.`, `&.` or `::` whose receiver is the match, an
index (`[]`, `[]=`), and the receiver of an attribute or index write (`x.a = 1`, `x.a ||= 1`,
`x[0] += 1`, a multiple-assignment target). Not an operator: `x.foo + 1` is a call in Ruby, but
counting it would split Ruby from Python, where `+` is not an attribute access, and no consumer
needs it. Parentheses are transparent, so `(x.foo).bar` is chained. A `do ... end` block binds to
the outermost call, so in `f x.foo do end` the block is `f`'s and `x.foo` is its argument, a last
link; in `x.foo(1) do end` the block is part of `foo`'s call and of the match. In Python the links
are an `Attribute`'s or `Subscript`'s `value`, which covers assignment targets the same way.

**Measured, not assumed, for the pack.** Read against every shipped rule: `webmock` uses it
(`default-response`, `empty-to-return`). `rspec/redundant-stub-return` does not need it:
`receive(:x).and_return(nil).and_return(1)`, `.with(1)` and `.once` after the removed link behave
the same with it gone, since a later implementation wins either way. `performance/reverse-each`
looks like a consumer and is not: its hazard is the *value* (`each` returns the receiver), which
an assignment, a `return` or an argument exposes as surely as a chained call. That needs "the value
is discarded", and a block's last expression is its return value -- the question turns on what
the block's caller does with it, which rwr cannot see. So that predicate is not built, and
`reverse-each` stays a finding.

**Amended: in Python a called attribute is its call.** `$S.to_return` matches the `func` of
`stub.to_return(1)`, and reading only `Attribute`/`Subscript` values left that match a last link
inside `stub.to_return(1).times(2)`, so the documented rule ported to Python wrote
`stub(1).times(2)`. Ruby has one call node there, and its chain position is the call's. So a
`Call`'s `func` that is an attribute or a name takes the call's position, and any other callee
(`x.foo()()`, `x[0]()`, `(lambda: f)()`) is a value called on -- Ruby's `.()`, a link. A statement
pattern is never called on, so `last_link:` on one is refused at load rather than matching nothing.

**Amended: `::` and `begin` read as `.` and parentheses do.** `x.foo::Y` looks a constant up on
the match's value and `begin; x.foo; end.y` calls `y` on it, yet both read as last links while
`x.foo::y` and `(x.foo).y` did not. A constant path's parent is a link, and a `begin` block's body
is transparent unless an `else` supplies the block's value.

*Amended: every branch that can supply a `begin`'s value is chained.* `begin; x.foo; rescue; else;
x.foo; end.y` read the `else` branch's `x.foo` as last, and a `rescue` branch's likewise, though
`.y` is called on either. Seeing through such a `begin` reads the body (or the `else` in its place)
and every `rescue` clause as chained, `ensure` not. The other fail-closed reading, not seeing
through at all, makes the body a last link again, which is the bug the amendment above fixed.

*Reverses if:* a rule needs operators counted as links (then a second value, not a redefinition),
or a real void-context predicate becomes answerable, at which point `last_link:` is one of its
cases and the two should be designed together.

## D153 - A rewrite whose caveat can be named ships under `unsafe:`, loud or silent

**Decided.** Governs the shipped pack; amends D117 and the pack README's "Safe by design".

**The rule, in one sentence: a rewrite whose behaviour change can be said in one sentence a reader
can check against their code may ship under `unsafe:` -- held back unless `--unsafe`, its reason
printed when it fires -- whether the change fails loud or silent, and whatever the rewrite buys.**

D117 drew the line at silence: loud-when-wrong stays a rewrite, silent-when-wrong becomes a lint.
And the README let only a measured gain (speed) carry a caveat, so a rewrite buying tidiness had to
be safe or absent. `webmock` is where both met real rules. `default-body` changes a body from
frozen to fresh, `default-headers` changes what an `after_request` callback reads, and
`json-content-type` adds a Content-Type that changes what HTTParty and Faraday parse. All three are
silent and buy only tidiness, and each names its change exactly, run through real WebMock. A
reader holding the reason can decide in a look whether their code mutates a body, reads a
callback's headers or parses by content type; that is the work a lint would have asked of them at
every site, done once for the run.

**The safeguard is disclosure.** The rule is held back by default, and its reason is printed
beside the edits it made. Being loud is one way a change discloses itself; a sentence is another,
and the more useful one, because it is there before the run rather than after the failure.

**What stays from D117.**

- **Precision is not disclosure.** A rule wrong at a high rate has a precision problem: a reason
  printed at every site is noise, and a run where a third of the edits are wrong is not made safe
  by saying so. `performance/pluck` (about a third of its sites on rails and mastodon name
  something other than a column) stays a lint.
- **No true positives, no rule.** `relation-count` stays deleted. A disclosed rewrite that is never
  right buys nothing.
- **Narrow before you disclose.** Where a `type:`, `type_not:` or `scope:` can make the change
  impossible, the rule narrows instead. `--unsafe` is a seam, not a setting.

**D117's other rules, re-read against this.** None is brought back in this change. `pluck` fails the
precision test and stays a lint. `relation-count` fails the true-positive test and stays deleted.
`possible-n-plus-one` proposes no rewrite at all, so the policy does not reach it. `sum` was
already a disclosed rewrite and is unchanged. None of D117's would qualify now that did not before.
Outside D117, `performance/reverse-each` would: its change is one sentence (the expression's value
is the original order, not the reversed copy) and its nine discourse sites are all void. Its
header argues against `unsafe:` on the grounds this record overturns; it is left as a finding
until someone measures it again.

*Reverses if:* `--unsafe` becomes a reflex (the held-back count grows until nobody reads the
reasons), or a disclosed reason proves to under-state its change on real code. Then the rules
admitted under this record go back to being findings, as D117 had them.
