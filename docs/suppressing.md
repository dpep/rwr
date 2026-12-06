# Suppressing findings

There are three ways to stop a finding failing a run, and they are not
interchangeable. Pick by what you actually believe:

| You believe | Use | Lifetime |
|---|---|---|
| The finding is **wrong** — the rule over-matches | a `where:` predicate | permanent, and portable to every repo |
| Code this change **touched** must be clean | `--diff` / `--since` | per run, no state |
| This one site is a **deliberate exception** | `# rwr:ignore` | permanent, visible at the site, reviewed with the code |

**Narrow before you suppress.** If you would have to explain why the finding is
*wrong*, fix the rule instead. A suppression records debt; recording debt that is
not debt leaves the rule broken for the next repo that runs it.

## Fixing the rule

If a rule flags names that are genuinely unrelated, it over-matches. Say so in
the rule:

```yaml
where:
  $C: { name_not: [ALL, TYPES, STATUSES] }
```

The finding then does not exist — it is not counted, not reported, and not debt.

## Scoping to a change

```sh
rwr check all --diff                       # not committed yet
rwr check all --since "origin/$GITHUB_BASE_REF"   # what this branch introduces
```

Nothing is recorded anywhere. Pre-existing sites are out of scope this run and
back in scope the moment someone touches their lines.

A scope bounds the suppression report too: a directive on a line the change
never touched is not counted as having accepted anything, and is not reported
stale either — its finding is still there, just not this run's to see. So a
`--diff` gate's acceptance count is the change's, not the whole file's.

## `# rwr:ignore`

```ruby
sleep 0.1  # rwr:ignore style/no-sleep

# rwr:ignore style/no-sleep, performance/detect -- flaky in CI, see PIE-4
def wait_for_worker
  sleep 0.1        # covered — the directive takes the whole method
end
```

`style/no-sleep` is a rule of your own, not one the pack ships — a directive names whatever rule id fired. Trailing on a line, or leading above one. It covers the **outermost statement
starting on the attached line**, so above a `def` it means the whole method,
nested blocks included, and it stops at that method's `end`.

If two directives both cover a finding — one above a `class`, one at the site —
the **narrower** one accepts it and the broader one is reported stale. So
deleting the broad one later narrows the blind spot instead of quietly widening
it, and the comment that documents the real exception is never the one you are
told to delete.

A reason may follow `--`. Rule ids are required: a bare `# rwr:ignore` is
reported as malformed and suppresses nothing, because a blanket ignore is one no
staleness check can audit.

The marker has to **open the comment**: `# rwr:ignore style/no-sleep` is a directive,
`# TODO: add rwr:ignore style/no-sleep here` is a note to yourself. A comment that merely mentions
the marker suppresses nothing, so writing about the convention never silences the code you were
writing about. A space after the `#` is optional.

There is deliberately **no `disable`/`enable` block form**. A forgotten
terminator silently suppresses the rest of a file, which is the invisible blind
spot rwr exists to refuse. If you need a wider exception than a statement, the
rule is probably mis-scoped — narrow it instead.

`rewrite` honours directives exactly as `check` does, because `check` is its
preview.

### In ERB templates

**In an ERB template a directive covers a line, not a statement:** findings that
start on its own line when the line holds anything else, and otherwise on the
next line of code. Write it in a comment tag, or as a Ruby comment inside a tag
(`security/html-safe` stands for a rule of your own):

```erb
<%= widget.label.html_safe %> <%# rwr:ignore security/html-safe %>

<%# rwr:ignore security/html-safe -- labels are escaped upstream %>
<%= widget.label.html_safe %>

<%
  # rwr:ignore security/html-safe
  label = widget.label.html_safe
%>
```

Lines holding only comments are skipped and a blank line stops the search, as in
Ruby. A directive above `<% widgets.each do |w| %>` covers that line only, not
the block -- put it on the line rwr reports. Stale, unknown and malformed
directives are reported exactly as in Ruby.

Haml and Slim are not parsed, so rwr raises no findings in them. A directive
there -- or in an HTML comment, or in ERB rwr could not parse -- suppresses
nothing and is reported:

```
rwr: 1 rwr:ignore directive(s) in template file(s) -- rwr honours one only in an ERB comment in a template it parses, so they suppressed nothing:
  app/views/widgets/show.html.haml:4
```

### In Python

A directive in a `.py` file is written and read exactly as in Ruby: same
marker, same rule ids, same reasons after `--`, same narrowest-wins rule.
Python's own shapes map onto Ruby's:

```python
# rwr:ignore style/no-sleep
@retry(times=3)          # covered -- above the decorators means the definition
def wait_for_worker():
    sleep(0.1)           # covered

if flaky:  # rwr:ignore style/no-sleep -- trailing a header covers the block
    sleep(0.1)           # covered
else:  # rwr:ignore style/no-sleep
    sleep(0.2)           # NOT covered -- an else/elif line starts no statement
```

A directive on the `def`/`class` line of a decorated definition, or directly
above it below the decorators, also covers the whole definition — the same
reach Ruby gives `memoize def m # rwr:ignore ...`. Between two decorators it
covers nothing and is reported stale. A marker inside a string is never a
directive: rwr reads comments from the Python tokenizer, not the text.

`check` and `rewrite` honour Python directives as they honour Ruby ones. `find`
takes a bare pattern, which has no rule id for a directive to name, so it reads
no directives in either language.

## A rename cannot be accepted in part

A rename is **one edit** spread over a definition and every call site. Accept
one end and the other end still moves, leaving code that calls a method which no
longer exists — so rwr refuses the whole run rather than writing half of it:

```
rwr: refused: 1 rwr:ignore directive(s) accept part of a rename. A rename is one edit across a
definition and every call site, so accepting part of it leaves the rest calling a method that no
longer exists. Nothing was written.
  app/models/account.rb:3: Account#display_name
rwr: delete the directive to rename every site -- or, if that site means a different method of the
same name, name the class it belongs to instead.
```

Exit 5, and nothing on disk changed. `check` refuses identically, so the preview
never disagrees with the apply.

Two ways forward. If you meant "do not rename this method at all", delete the
directive and do not run the rename. If you meant "this site is a *different*
method that happens to share the name", say which class you meant —
`Billing::Account#display_name` — and rwr will leave the others alone.

This applies only to rules that **move a definition**. A rule like
`style/return-nil` rewrites sites that do not refer to each other, so accepting
one is exactly what a directive is for, and `find` writes nothing at all — both
honour directives as usual.

## What a suppression can never do

**Silence itself.** Every run says how many findings were accepted and which
directives have nothing left to accept, in text and in `-j`:

```
rwr: 2 finding(s) accepted by rwr:ignore directive(s)
rwr: 1 stale rwr:ignore rule id(s) -- nothing left to accept there:
  app/models/order.rb:14: style/return-nil -- delete the comment
```

A stale directive does not fail the build — its finding is already gone, so what
remains is tidying — but it is never invisible. This is the mechanism that stops
a suppression list becoming a permanent monument to work nobody did.

**Name a rule the run does not have and it says that too**, as
`unknown_suppressions`, separately from stale:

```
rwr: 1 rwr:ignore rule id(s) name a rule this run does not have, so they suppressed nothing:
  app/models/order.rb:14: style/return_nil -- did you mean `style/return-nil`?
```

The two mean opposite things. **Stale**: rwr ran that rule and it fired nowhere,
so the comment is finished work — delete it. **Unknown**: rwr never ran that rule
at all, so nothing was suppressed and whatever the comment meant to accept is
probably still live. The suggestion appears when the id differs only by
namespace, case or separator, which is a typo rather than another pack's id.

**Touch the residue report.** Directives suppress findings and edits. The account
of what rwr could not see is the product, and nothing here can quiet it.

The directive comment is not residue either, in the other direction: it is an
instruction to rwr rather than prose about the code, so it neither counts toward
the blind-spot total nor asks to be reviewed — which would have been a blind spot
you could only drain by deleting the suppression.

## Which id to write

A directive names whatever id the run prints, and that depends on how the rule
was named:

| How you ran it | The id |
|---|---|
| a rule file | its `id:`, or the file's stem — `rename.yml` is `rename` |
| a rule in a pack directory | its path within the pack — `style/return-nil` |
| a method designator on the command line | the designator itself — `Account#display_name` |

A designator id is the one to write for `rwr find`. Under `check` or `rewrite`
with `-r`, the same directive refuses the run — see above; a rename has no
half.

So the same rename suppresses under `rename` from a file and under
`Account#display_name` inline, and CI logs name it differently depending on which
one the job runs. Pick one form per repository and a directive written today
still works next month. If in doubt, run the command and read the id back out of
`-j`.
