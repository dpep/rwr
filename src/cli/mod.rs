//! CLI surface: argument parsing, structured output, exit codes.
//!
//! The contract here is public from v0.1 (decision D17) and is specified in
//! `docs/internal/cli-conventions.md`. Conventions are inherited from `rq` so that an
//! agent which has learned one of these tools has learned the others.

use crate::engine::{Finding, Rejection, Residue};
use crate::pattern::{matcher, prefilter, prepare};
use crate::profile;
use crate::python;
use crate::residue;
use crate::rewrite;
use crate::rule;
use crate::rule::Lang;
use crate::source;

use clap::{Args, CommandFactory, Parser, Subcommand};
use rayon::prelude::*;
use serde::Serialize;
use std::process::ExitCode;

/// Process exit status.
///
/// The split that matters is [`Exit::Retryable`] vs [`Exit::Refused`]: an agent
/// branches on the exit code before it parses any JSON, and collapsing the two
/// would make it either abandon recoverable work or spin on unrecoverable work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Exit {
    /// Verb-dependent success. `find`: matched. `check`: clean. `rewrite`:
    /// applied, *or* nothing to apply -- writing nothing is not a failure.
    Ok,
    /// Verb-dependent negative result — not an error in either polarity.
    /// `find`: nothing matched. `check`: violations found. `rewrite`: the one
    /// case where it falls short without refusing -- a rename that moved call
    /// sites and no definition, so the edit is written but half applied (D122).
    Negative,
    /// I/O, internal, or usage failure. `2` because grep, ripgrep, ruff,
    /// rubocop, biome, jq and semgrep all agree it means "something went
    /// wrong" — an agent that learned any of them would misread anything else.
    Error,
    /// The *pattern or rule* failed to parse, as distinct from a source file
    /// failing to parse. jq splits these the same way (compile vs runtime).
    PatternError,
    /// Matches were skipped because they sat inside a rewritten range.
    /// Rerunning the same command makes progress.
    Retryable,
    /// Ambiguity that needs judgement. Rerunning changes nothing.
    Refused,
}

impl Exit {
    /// The numeric status. Public contract — see the table in
    /// `docs/internal/cli-conventions.md`; `exit_codes_are_stable` pins it.
    pub(crate) fn code(self) -> u8 {
        match self {
            Exit::Ok => 0,
            Exit::Negative => 1,
            Exit::Error => 2,
            Exit::PatternError => 3,
            Exit::Retryable => 4,
            Exit::Refused => 5,
        }
    }
}

impl From<Exit> for ExitCode {
    fn from(e: Exit) -> Self {
        ExitCode::from(e.code())
    }
}

/// How results are rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Output {
    /// Human-readable. Progress UI is allowed only in this mode, and only on a TTY.
    Text,
    /// One pretty-printed array (multi-row) or object (single result).
    Json,
    /// One compact object per line.
    Ndjson,
}

/// Flags shared by every subcommand.
///
/// Every command that prints anything honors `--json`/`--ndjson`, not just the
/// search path — see `docs/internal/cli-conventions.md`.
#[derive(Debug, Args)]
pub(crate) struct Common {
    /// Emit results as JSON (pretty array or object).
    #[arg(short = 'j', long, global = true)]
    json: bool,

    /// Emit results as newline-delimited JSON, one compact object per line.
    #[arg(short = 'J', long, global = true, conflicts_with = "json")]
    ndjson: bool,

    /// Restrict to files under this repo-relative directory (repeatable).
    #[arg(short = 'p', long, value_name = "DIR", global = true)]
    path: Vec<String>,

    /// Include generated and vendored code, which is skipped by default.
    #[arg(long, global = true)]
    include_vendored: bool,

    /// Explain each result: which constraint declined a candidate, and why a
    /// rule was held back.
    ///
    /// Scoped, this is the rule-authoring loop: `rwr check r.yml app.rb:5 -e`
    /// says what stopped the match at one site.
    #[arg(short = 'e', long, global = true)]
    explain: bool,

    /// Restrict to lines that are not committed yet -- the pre-commit case.
    ///
    /// What makes `check` adoptable on a codebase that has never run it: a rule
    /// with two thousand pre-existing sites must not fail a pull request that
    /// added three.
    ///
    /// Takes no value, deliberately. As `--diff [<REV>]` it swallowed a
    /// following path as its revision, so `--diff app/` built the range
    /// `app/...` and failed inside git. Deciding by looking at whether `app/`
    /// exists on disk would be the guess D31 already refused for `-r`.
    #[arg(long, global = true)]
    diff: bool,

    /// Restrict to lines this branch introduces, as `REV...HEAD`. With
    /// `--diff`, the working tree too.
    ///
    /// The CI half of the pair: a pull-request gate knows its base branch
    /// (`--since "$GITHUB_BASE_REF"`) but not which lines moved.
    #[arg(long, global = true, value_name = "REV")]
    since: Option<String>,

    /// The Ruby version to target, e.g. `3.1`.
    ///
    /// Detected from `.ruby-version`, a Gemfile `ruby` line, or a gemspec's
    /// `required_ruby_version` when not given.
    #[arg(long, global = true, value_name = "X.Y")]
    ruby: Option<String>,

    /// Include rules that can change behaviour, printing why for each.
    ///
    /// Ruby is dynamically typed, so most interesting rewrites have an input
    /// that breaks them. Those rules are held back by default and the run says
    /// how many, rather than reporting a zero that reads like a clean tree.
    #[arg(long = "unsafe", global = true)]
    unsafe_rules: bool,

    /// Report where the time went, as a phase table on stderr.
    ///
    /// `RWR_PROFILE` in the environment enables it too, so a shipped binary can
    /// be measured in place.
    #[arg(long, global = true)]
    profile: bool,
}

/// The shell rwr is being run from, if `$SHELL` names one it can generate for.
///
/// Naming your own shell to a tool that is already running inside it is the
/// kind of small friction nobody reports and everybody feels.
fn current_shell() -> Option<clap_complete::Shell> {
    clap_complete::Shell::from_shell_path(std::env::var_os("SHELL")?)
}

/// The replacement a run was given, with `--delete` spelled as the empty one.
fn template(replace: Option<&str>, delete: bool) -> Option<&str> {
    if delete { Some("") } else { replace }
}

/// Where this run is pointed, for questions that are properties of the *repo*
/// rather than of a file: which git repository, and which Ruby version.
fn scope_start(paths: &[String], common: &Common) -> std::path::PathBuf {
    paths
        .first()
        .or_else(|| common.path.first())
        .map_or_else(|| std::path::PathBuf::from("."), std::path::PathBuf::from)
}

/// The paths a run was given, resolved into somewhere to walk and -- when they
/// carried `:N` or `:N-M` suffixes -- the lines to restrict to.
///
/// A path that does not exist is an error rather than an empty walk. `rwr check
/// all app/typo` exited 0 and reported a clean tree, which in CI is a green gate
/// that checked nothing: the same vacuous pass that ruled out guessing a default
/// branch.
fn targets(
    paths: &[String],
    common: &Common,
) -> Result<(Vec<String>, Option<crate::diff::Changed>), String> {
    let mut walk: Vec<String> = Vec::new();
    let mut lines: Vec<(std::path::PathBuf, (u32, u32))> = Vec::new();
    let mut bare: Vec<&str> = Vec::new();

    let exists = |p: &str| std::path::Path::new(p).exists();
    for arg in paths.iter().chain(common.path.iter()) {
        match crate::diff::split_lines(arg)? {
            // A file named `foo.rb:3` is legal and vanishingly rare, so the
            // literal reading is the fallback rather than a coin flip -- and
            // when neither reading exists the error names both.
            Some(crate::diff::Lines { path, range }) if exists(path) => {
                let absolute = std::path::Path::new(path)
                    .canonicalize()
                    .map_err(|e| format!("cannot resolve {path}: {e}"))?;
                crate::diff::within(arg, &absolute, range)?;
                lines.push((absolute, range));
                walk.push(path.to_string());
            }
            Some(crate::diff::Lines { path, .. }) if !exists(arg) => {
                return Err(format!("no such path: {path} (nor {arg})"));
            }
            // `--diff main` used to work. It now reads `main` as a path,
            // which is right but unhelpful on its own.
            _ if !exists(arg) && common.diff => {
                return Err(format!(
                    "no such path: {arg} -- for a revision, --since {arg}"
                ));
            }
            _ if !exists(arg) => return Err(format!("no such path: {arg}")),
            _ => {
                bare.push(arg);
                walk.push(arg.clone());
            }
        }
    }

    if lines.is_empty() {
        return Ok((walk, None));
    }
    // Mixing the two would silently drop the unscoped paths: a `Changed` covers
    // the files it names and nothing else, so `app/ lib/x.rb:3` would check
    // three lines and call `app/` clean.
    if let Some(unscoped) = bare.first() {
        return Err(format!(
            "{unscoped} names no lines, but another path does -- give every path \
             a `:N` range, or none"
        ));
    }
    if common.diff || common.since.is_some() {
        return Err(
            "--diff/--since and a `:N` range are two answers to which lines to check; \
             give one"
                .to_string(),
        );
    }
    Ok((walk, Some(crate::diff::Changed::from_lines(lines))))
}

/// Narrow a walked file list to the files a change touched.
///
/// Cheap and first: a diff-scoped run over a large repo should not read files
/// the change never went near.
fn only_changed(
    files: Vec<std::path::PathBuf>,
    changed: Option<&crate::diff::Changed>,
) -> Vec<std::path::PathBuf> {
    let Some(changed) = changed else { return files };
    files
        .into_iter()
        .filter(|p| {
            p.canonicalize()
                .is_ok_and(|absolute| changed.covers(&absolute))
        })
        .collect()
}

impl Common {
    /// The changed lines to restrict to, when `--diff` was given.
    ///
    /// `Err` is a hard failure rather than an empty scope: "no lines changed"
    /// and "git could not tell me" produce the same clean exit otherwise, and
    /// only one of them means the tree is clean.
    fn changed(&self, start: &std::path::Path) -> Result<Option<crate::diff::Changed>, String> {
        if !self.diff && self.since.is_none() {
            return Ok(None);
        }
        crate::diff::from_git(self.since.as_deref(), self.diff, start).map(Some)
    }

    pub(crate) fn output(&self) -> Output {
        match (self.json, self.ndjson) {
            (_, true) => Output::Ndjson,
            (true, _) => Output::Json,
            _ => Output::Text,
        }
    }
}

#[derive(Debug, Parser)]
#[command(name = "rwr", version, about, long_about = None)]
#[command(args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Shorthand: the shape or method to find. `rwr 'foo($A)'` is
    /// `rwr find 'foo($A)'`; adding `-r` makes it `rwr check`.
    ///
    /// A shape carries `$A` placeholders; a method is Ruby's own notation
    /// (`Account#display_name`, `Account.display_name`, `#display_name`). See
    /// `rwr find --help`.
    ///
    /// Read-only by construction: writing always requires typing `rewrite`, so
    /// terseness never buys a foot-gun (D30).
    #[arg(value_name = "PATTERN", value_hint = clap::ValueHint::Other)]
    pattern: Option<String>,

    /// Files or directories to search, rg-style. Sugar for repeated `--path`.
    #[arg(value_name = "PATH", value_hint = clap::ValueHint::AnyPath)]
    paths: Vec<String>,

    /// Replacement template — previews the diff.
    ///
    /// A flag rather than a second positional, so trailing arguments are
    /// unambiguously paths: deciding between the two by probing the filesystem
    /// would be a guess, and principle 2 is refuse rather than guess (D31).
    #[arg(short = 'r', long = "replace", value_name = "TEMPLATE")]
    replace: Option<String>,

    /// Delete what matches, rather than replacing it — previews the diff.
    #[arg(short = 'd', long = "delete", conflicts_with = "replace")]
    delete: bool,

    /// Print a shell completion script. Defaults to the shell you are in.
    #[arg(long, value_name = "SHELL", num_args = 0..=1)]
    completions: Option<Option<clap_complete::Shell>>,

    #[command(flatten)]
    common: Common,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Find a shape of code, or every site of a method. Read-only.
    ///
    /// Reports every match including nested ones, with nesting metadata —
    /// find is observation, and suppressing would be a lie (decision D15).
    Find {
        /// A shape, or a method.
        ///
        /// A *shape* is Ruby or Python with placeholders: `$NAME` captures a
        /// node, `*$NAME` a run of them (`**$NAME` inside a hash or a call),
        /// `_` and `*_` match without capturing. Each file is searched in its
        /// own language, wherever the shape is valid there.
        ///
        /// A *method* is Ruby's own notation: `Account#display_name`
        /// instance, `Account.display_name` class, `#display_name` on any
        /// class. It reports the definition, calls on a receiver resolving to
        /// that class or a subclass, `send`/`try` with a literal name, the
        /// `attr_*` and visibility macros, and implicit-self calls — where a
        /// shape reports only the spelling you wrote.
        ///
        /// `#` starts a Ruby comment, which is why the notation exists: bare,
        /// `Account#display_name` is the constant `Account` and a comment.
        /// Going the other way, write `Account.display_name()` for the literal
        /// call shape.
        #[arg(value_name = "PATTERN", value_hint = clap::ValueHint::Other)]
        pattern: String,

        /// Files or directories to search. Sugar for repeated `--path`.
        #[arg(value_name = "PATH", value_hint = clap::ValueHint::AnyPath)]
        paths: Vec<String>,

        /// Search only this language's files (repeatable). Default: both.
        ///
        /// Each file is parsed by its extension. A pattern valid in only one
        /// language searches that language, and the run reports how many
        /// files of the other were not searched. Python is experimental.
        #[arg(long = "lang", value_enum, value_name = "LANG")]
        lang: Vec<Lang>,
    },

    /// Show what a rule would change, without writing. Serves both CI
    /// enforcement and human preview.
    ///
    /// Polarity is deliberately inverted from `find`: a rule that matches
    /// nothing is the *success* state here, because pre-commit's contract is
    /// "exit nonzero on failure" and a clean tree must not block a commit.
    /// That same polarity reads correctly as a preview — exit 1 means "there is
    /// work to do." ast-grep splits `run` and `scan` the same way.
    Check {
        /// A rule file or directory of them, a method in Ruby's notation
        /// (`Account#display_name`), or a pattern with `-r`.
        #[arg(value_name = "RULE", value_hint = clap::ValueHint::AnyPath)]
        rule: String,

        /// Files or directories to scope to. Sugar for repeated `--path`.
        #[arg(value_name = "PATH", value_hint = clap::ValueHint::AnyPath)]
        paths: Vec<String>,

        /// Replacement template; with it, `rule` is read as a pattern or a
        /// method rather than a file.
        ///
        /// For a method it is the *new name*, and the whole rename follows —
        /// definition, dispatchers, macros, implicit self. For a pattern it is
        /// what the match is rewritten to.
        #[arg(short = 'r', long = "replace", value_name = "TEMPLATE")]
        replace: Option<String>,

        /// Delete what matches instead of replacing it; with it, `rule` is read
        /// as a pattern rather than a file.
        ///
        /// Deletion takes the whole *unit*: the match, the comments directly
        /// above it, and its line. `-r ''` means the same and reads worse.
        ///
        /// Not available for a method: its definition and its call sites go
        /// separately, and rwr will not guess which you meant.
        #[arg(short = 'd', long = "delete", conflicts_with = "replace")]
        delete: bool,
    },

    /// Run a rule's own fixtures, pinning what it does.
    ///
    /// The object is the *rule*, not a codebase -- which is why this is a verb
    /// rather than a mode of `check`. It walks nothing and takes no paths, so
    /// two thirds of `check`'s flags would have had to be rejected as a mode.
    Test {
        /// A rule file, a directory of them, or a built-in name.
        #[arg(value_name = "RULE", value_hint = clap::ValueHint::AnyPath)]
        rule: String,
    },

    /// Apply a rewrite rule, writing the changes to disk.
    ///
    /// The verb carries the mode — there is no `--write` or `--dry-run`, because
    /// a command named `rewrite` that did not rewrite would be a mismatch no
    /// documentation fixes. To see what would happen, use `check` (D29).
    Rewrite {
        /// A rule file, a method in Ruby's notation (`Account#display_name`),
        /// or a pattern with `-r`.
        ///
        /// A method needs `-r <new_name>`. Without one there is nothing to
        /// write, and rwr refuses rather than listing its sites and exiting 0
        /// having changed nothing.
        #[arg(value_name = "RULE", value_hint = clap::ValueHint::AnyPath)]
        rule: String,

        /// Files or directories to scope to. Sugar for repeated `--path`.
        #[arg(value_name = "PATH", value_hint = clap::ValueHint::AnyPath)]
        paths: Vec<String>,

        /// Replacement template; with it, `rule` is read as a pattern or a
        /// method rather than a file.
        ///
        /// For a method it is the *new name*, and the whole rename follows —
        /// definition, dispatchers, macros, implicit self. For a pattern it is
        /// what the match is rewritten to.
        #[arg(short = 'r', long = "replace", value_name = "TEMPLATE")]
        replace: Option<String>,

        /// Delete what matches instead of replacing it; with it, `rule` is read
        /// as a pattern rather than a file.
        ///
        /// Deletion takes the whole *unit*: the match, the comments directly
        /// above it, and its line. `-r ''` means the same and reads worse.
        ///
        /// Not available for a method: its definition and its call sites go
        /// separately, and rwr will not guess which you meant.
        #[arg(short = 'd', long = "delete", conflicts_with = "replace")]
        delete: bool,
    },
}

/// Parse arguments and dispatch. Returns the process exit status.
pub fn run() -> ExitCode {
    let cli = Cli::parse();

    // First: this prints a script and exits, so it must not depend on the rest
    // of the arguments making sense.
    if let Some(asked) = cli.completions {
        let Some(shell) = asked.or_else(current_shell) else {
            eprintln!(
                "rwr: cannot tell which shell this is — name one: \
                 --completions bash|zsh|fish|elvish|powershell"
            );
            return Exit::Error.into();
        };
        clap_complete::generate(shell, &mut Cli::command(), "rwr", &mut std::io::stdout());
        return Exit::Ok.into();
    }

    let out = cli.common.output();
    profile::enable_from(cli.common.profile);

    // The shorthand desugars to a verb; it can only ever reach a read-only one.
    let command = match (cli.command, cli.pattern) {
        (Some(c), _) => c,
        (None, Some(pattern)) => match (cli.replace, cli.delete) {
            (None, false) => Command::Find {
                pattern,
                paths: cli.paths,
                lang: Vec::new(),
            },
            // Still read-only: the shorthand previews, and writing always
            // requires typing `rewrite` (D30).
            (replace, delete) => Command::Check {
                rule: pattern,
                paths: cli.paths,
                replace,
                delete,
            },
        },
        (None, None) => {
            eprintln!("rwr: give a pattern, or a subcommand — see `rwr --help`");
            return Exit::Error.into();
        }
    };

    match command {
        Command::Find {
            pattern,
            paths,
            lang,
        } => cmd_find(&pattern, &paths, &lang, &cli.common, out),
        Command::Test { rule } => cmd_test(&rule, out),
        // `-d` is `-r ''` with a name: an empty template is a deletion, and
        // spelling it as a flag says so out loud.
        Command::Check {
            rule,
            paths,
            replace,
            delete,
        } => cmd_apply(
            &rule,
            &paths,
            template(replace.as_deref(), delete),
            Mode::Check,
            &cli.common,
            out,
            true,
        ),
        Command::Rewrite {
            rule,
            paths,
            replace,
            delete,
        } => cmd_apply(
            &rule,
            &paths,
            template(replace.as_deref(), delete),
            Mode::Rewrite,
            &cli.common,
            out,
            true,
        ),
    }
}

/// Emit one report: `-j` pretty, `-J` the same object on one line.
///
/// Every verb emits the same document under both flags. A row-per-match stream
/// was tried for `find` and is what D5 reversed: rows have nowhere to carry
/// residue, the unread files or the reading taken, and a mode that cannot carry
/// the account of blind spots is a mode rwr should not have.
fn emit_document<T: Serialize>(out: Output, value: &T) -> Option<ExitCode> {
    let rendered = match out {
        Output::Json => serde_json::to_string_pretty(value),
        Output::Ndjson => serde_json::to_string(value),
        Output::Text => return None,
    };
    match rendered {
        Ok(text) => println!("{text}"),
        Err(e) => {
            eprintln!("rwr: {e}");
            return Some(Exit::Error.into());
        }
    }
    None
}

/// How many residue occurrences to list before summarising the rest.
///
/// A broad rule can leave thousands, and an unbounded list is not a report
/// anyone reads. Counts by class stay exact; only the detail is capped.
const RESIDUE_DETAIL_CAP: usize = 40;

/// Print which rules of a pack accounted for the edits.
///
/// Only when more than one fired: a single-rule run already said everything in
/// its file lines, and naming the rule there would be noise.
fn report_by_rule(changed: &[Changed]) {
    // First-seen order is the order the rules ran in, which is the order a
    // reader of the pack expects.
    let mut totals: Vec<(String, usize)> = Vec::new();
    for hit in changed.iter().flat_map(|c| &c.rules) {
        match totals.iter_mut().find(|(id, _)| *id == hit.rule) {
            Some((_, n)) => *n += hit.sites,
            None => totals.push((hit.rule.clone(), hit.sites)),
        }
    }
    if totals.len() < 2 {
        return;
    }
    let width = totals.iter().map(|(id, _)| id.len()).max().unwrap_or(0);
    println!();
    for (id, n) in &totals {
        println!("  {id:<width$}  {n} site(s)");
    }
}

/// Say where a scoped run wrote past the lines it was given.
///
/// Unconditional, like the suppression audit below and for the same reason: a
/// scope is a promise about which lines a run may touch, and a site rwr cannot
/// rewrite in half breaks it legitimately. Finding that out from the diff
/// afterwards is finding out too late.
fn report_widened(widened: &[crate::engine::Widened]) {
    if widened.is_empty() {
        return;
    }
    eprintln!(
        "rwr: {} site(s) span lines the scope did not name -- a site is rewritten \
         whole or not at all:",
        widened.len()
    );
    for w in widened.iter().take(RESIDUE_DETAIL_CAP) {
        eprintln!("  {}:{}-{}", w.file, w.line, w.last);
    }
    if widened.len() > RESIDUE_DETAIL_CAP {
        eprintln!("  ... and {} more", widened.len() - RESIDUE_DETAIL_CAP);
    }
}

/// Say what a suppression accepted, and what it no longer accepts.
///
/// Unconditional, unlike rejections. A mechanism that can silence a run must
/// never be able to silence itself -- a baseline or a directive nobody sees is
/// how RuboCop's todo file became permanent. The counts print even when the
/// reader would rather they did not.
fn report_suppressions(
    suppressed: &[crate::suppress::Suppressed],
    stale: &[crate::suppress::Stale],
    unknown: &[crate::suppress::Unknown],
    malformed: &[crate::suppress::Malformed],
    in_templates: &[crate::suppress::InTemplate],
) {
    if !suppressed.is_empty() {
        eprintln!(
            "rwr: {} finding(s) accepted by rwr:ignore directive(s)",
            suppressed.len()
        );
    }
    if !stale.is_empty() {
        // Reported, not failed: the drain is not forced. A stale directive
        // cannot keep silencing anything -- its finding is already gone -- so
        // what is left is tidying, and tidying does not block a commit.
        eprintln!(
            "rwr: {} stale rwr:ignore rule id(s) -- nothing left to accept there:",
            stale.len()
        );
        for d in stale.iter().take(RESIDUE_DETAIL_CAP) {
            eprintln!("  {}:{}: {} -- delete the comment", d.file, d.line, d.rule);
        }
        if stale.len() > RESIDUE_DETAIL_CAP {
            eprintln!("  ... and {} more", stale.len() - RESIDUE_DETAIL_CAP);
        }
    }
    if !unknown.is_empty() {
        // Said plainly, because the directive is not doing what its author
        // thinks: it silenced nothing, and whatever it meant to accept is
        // still live. A suppression's one forbidden outcome is silence.
        eprintln!(
            "rwr: {} rwr:ignore rule id(s) name a rule this run does not have, \
             so they suppressed nothing:",
            unknown.len()
        );
        for d in unknown.iter().take(RESIDUE_DETAIL_CAP) {
            match &d.did_you_mean {
                Some(id) => eprintln!(
                    "  {}:{}: {} -- did you mean `{id}`?",
                    d.file, d.line, d.rule
                ),
                None => eprintln!(
                    "  {}:{}: {} -- no rule of that name was loaded",
                    d.file, d.line, d.rule
                ),
            }
        }
        if unknown.len() > RESIDUE_DETAIL_CAP {
            eprintln!("  ... and {} more", unknown.len() - RESIDUE_DETAIL_CAP);
        }
    }
    for d in malformed {
        eprintln!("rwr: {}:{}: rwr:ignore {}", d.file, d.line, d.why);
    }
    if !in_templates.is_empty() {
        // Outside an ERB comment, or in a template rwr does not parse, a
        // marker accepts nothing -- and saying so is the whole of the answer.
        eprintln!(
            "rwr: {} rwr:ignore directive(s) in template file(s) -- rwr honours one only in \
             an ERB comment in a template it parses, so they suppressed nothing:",
            in_templates.len()
        );
        for d in in_templates.iter().take(RESIDUE_DETAIL_CAP) {
            eprintln!("  {}:{}", d.file, d.line);
        }
        if in_templates.len() > RESIDUE_DETAIL_CAP {
            eprintln!("  ... and {} more", in_templates.len() - RESIDUE_DETAIL_CAP);
        }
    }
}

/// Directives written in the templates a run walked past.
///
/// Read here rather than in the template matcher loop, because a template that
/// does not parse never reaches that loop and a directive in one is exactly as
/// inert -- and exactly as much owed a report.
fn template_directives(templates: &[std::path::PathBuf]) -> Vec<crate::suppress::InTemplate> {
    templates
        .iter()
        .flat_map(|path| {
            let source = source::open(path);
            crate::suppress::in_template(source.bytes(), &path.display().to_string())
        })
        .collect()
}

/// Say why candidates were declined.
///
/// Behind `-e`, unlike residue: a rejection is detail about a site the rule
/// *correctly* refused, not a blind spot. The account of what rwr could not see
/// stays unconditional; this is debugging.
fn report_rejections(rejections: &[Rejection]) {
    if rejections.is_empty() {
        return;
    }
    println!();
    for r in rejections {
        let rule = r.rule.as_deref().unwrap_or("pattern");
        println!(
            "{}:{}:{}: {rule}: matched, then declined",
            r.file, r.line, r.col
        );
        match (&r.capture, &r.bound) {
            (Some(capture), Some(bound)) => {
                println!("  {capture} bound `{bound}` -- {}", r.detail);
            }
            (Some(capture), None) => println!("  {capture} -- {}", r.detail),
            _ => println!("  {}", r.detail),
        }
    }
}

/// Report what a text search found in the files rwr cannot parse.
///
/// Grep-grade, and labelled as such. Templates embed Ruby that no parser here
/// reads, so the choice is between saying nothing about them -- which makes a
/// rename under-report, the dangerous direction -- and saying something weaker
/// than usual and marking it weaker. The second is better, as long as the mark
/// is honest.
fn report_text_residue(found: &[Residue], templates: usize, searched: bool) {
    if templates == 0 {
        return;
    }
    // Text search looks for the names a rule moves; a rule that moves none
    // has nothing to look for, so those templates went unsearched.
    if !searched {
        eprintln!(
            "\n{templates} template file(s) could not be parsed and were not searched \
             (not ERB, or ERB whose tags do not stitch into Ruby)."
        );
        return;
    }
    if found.is_empty() {
        eprintln!(
            "\n{templates} template file(s) could not be parsed and were searched by \
             text instead; they mention nothing."
        );
        return;
    }
    eprintln!(
        "\n{} occurrence(s) in {templates} template file(s) that could not be parsed, \
         found by text search instead -- these may be comments or unrelated text:",
        found.len()
    );
    for r in found.iter().take(RESIDUE_DETAIL_CAP) {
        eprintln!("  {}:{}:{}: {}", r.file, r.line, r.col, r.text.trim());
    }
    if found.len() > RESIDUE_DETAIL_CAP {
        eprintln!("  ... and {} more", found.len() - RESIDUE_DETAIL_CAP);
    }
}

/// Record a path rwr could not use, from inside the parallel walk.
fn note(sink: &std::sync::Mutex<Vec<String>>, path: &std::path::Path) {
    if let Ok(mut sink) = sink.lock() {
        sink.push(path.display().to_string());
    }
}

/// Name the files rwr did not read.
///
/// Two lists rather than one: a syntax error and a permission error are the
/// same blind spot with opposite fixes, and an unreadable file used to answer
/// byte-for-byte as an empty directory does.
fn report_unread(unparsed: &[String], unreadable: &[String]) {
    for (files, what) in [
        (unparsed, "Ruby file(s) did not parse and were not read"),
        (unreadable, "file(s) could not be read"),
    ] {
        if files.is_empty() {
            continue;
        }
        eprintln!("rwr: {} {what}:", files.len());
        for file in files.iter().take(RESIDUE_DETAIL_CAP) {
            eprintln!("  {file}");
        }
        if files.len() > RESIDUE_DETAIL_CAP {
            eprintln!("  ... and {} more", files.len() - RESIDUE_DETAIL_CAP);
        }
    }
}

/// Name the files of another language that did not parse.
fn report_unparsed(files: &[String], lang: &str) {
    if files.is_empty() {
        return;
    }
    eprintln!(
        "rwr: {} {lang} file(s) did not parse and were not read:",
        files.len()
    );
    for file in files.iter().take(RESIDUE_DETAIL_CAP) {
        eprintln!("  {file}");
    }
    if files.len() > RESIDUE_DETAIL_CAP {
        eprintln!("  ... and {} more", files.len() - RESIDUE_DETAIL_CAP);
    }
}

/// Text-search the templates that got no structural read.
///
/// This is what turns "356 files were not searched" into "here are the three
/// views that mention the name" -- the difference between naming a blind spot
/// and doing something about it. Shared by every verb, so `find` and `check`
/// cannot answer differently about the same templates.
fn text_residue(
    templates: &[std::path::PathBuf],
    anchors: &[(Option<String>, Vec<u8>)],
    parsed: &std::collections::HashSet<&str>,
) -> Vec<Residue> {
    if anchors.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<Residue> = templates
        .par_iter()
        .flat_map_iter(|path| {
            let file = path.display().to_string();
            let mut here = Vec::new();
            // One rwr parsed has real evidence and needs no guess.
            if parsed.contains(file.as_str()) {
                return here.into_iter();
            }
            let mapped = source::open(path);
            let bytes = mapped.bytes();
            for (rule, anchor) in anchors {
                for at in source::identifier_offsets(bytes, anchor) {
                    let (line, col) = source::line_col(bytes, at);
                    here.push(Residue {
                        file: file.clone(),
                        line,
                        col,
                        context: residue::Context::Text,
                        rule: rule.clone(),
                        text: source::line_at(bytes, at),
                    });
                }
            }
            here.into_iter()
        })
        .collect();
    // Sort on the same key the dedup uses: `dedup_by_key` drops only *adjacent*
    // duplicates, so without `col` two occurrences on one line interleave and
    // every per-sub-rule copy survives. One designator once gave 14 entries for
    // 2 distinct sites.
    found.sort_by(|a, b| (&a.file, a.line, a.col).cmp(&(&b.file, b.line, b.col)));
    found.dedup_by_key(|r| (r.file.clone(), r.line, r.col));
    found
}

/// Print what the finding rules flagged.
///
/// Separate from the edit list because it is a different kind of answer: these
/// are shapes a human has to judge, not changes a tool is proposing. A review
/// rule's findings get their own block, with the reason that makes one real.
fn report_findings(findings: &[Flagged]) {
    let (asked, flagged): (Vec<&Flagged>, Vec<&Flagged>) =
        findings.iter().partition(|f| f.review.is_some());
    if !flagged.is_empty() {
        println!("\n{} finding(s), no edit proposed:", flagged.len());
        report_finding_groups(&flagged);
    }
    if !asked.is_empty() {
        println!(
            "\n{} finding(s) worth a look, not necessarily wrong (these do not fail `check`):",
            asked.len()
        );
        report_finding_groups(&asked);
    }
}

/// Each rule's findings under its description, and its `review:` reason if any.
fn report_finding_groups(findings: &[&Flagged]) {
    let mut rules: Vec<&str> = findings.iter().map(|f| f.finding.rule.as_str()).collect();
    rules.sort_unstable();
    rules.dedup();
    for rule in rules {
        let mine: Vec<&Flagged> = findings
            .iter()
            .copied()
            .filter(|f| f.finding.rule == rule)
            .collect();
        let note = mine.first().map_or("", |f| f.finding.note.as_str());
        println!("\n  {rule} — {note}");
        if let Some(why) = mine.first().and_then(|f| f.review) {
            println!("    review: {why}");
        }
        for f in mine.iter().take(RESIDUE_DETAIL_CAP).map(|f| f.finding) {
            println!("    {}:{}:{}: {}", f.file, f.line, f.col, f.text);
        }
        if mine.len() > RESIDUE_DETAIL_CAP {
            println!("    ... and {} more", mine.len() - RESIDUE_DETAIL_CAP);
        }
    }
}

/// Warn when one rule renamed across more than one class.
///
/// `Account#display_name` and `Company#display_name` are different methods. A
/// rule with no `type:` constraint renames both, at exit 0, and nothing else in
/// the tool notices -- Q10 calls this the real danger, against which the refusal
/// contract does not protect, because there is no conflict to detect.
///
/// A warning rather than a refusal: a genuinely repo-wide rename is legitimate,
/// and refusing it would train people to reach for a flag that disables the
/// check. What they need is to be told, once, with the fix.
fn report_spread(classes: &[&String], write: bool) {
    let mut distinct: Vec<&str> = classes.iter().map(|c| c.as_str()).collect();
    distinct.sort_unstable();
    distinct.dedup();
    if distinct.len() < 2 {
        return;
    }
    // The same verb the per-file lines use: `check` has rewritten nothing.
    let verb = if write { "rewrote" } else { "would rewrite" };
    eprintln!(
        "\nwarning: {verb} receivers of {} different classes ({}). These are \
         different methods that share a name -- narrow with \
         `where: {{ $R: {{ type: ... }} }}` if only one was meant.",
        distinct.len(),
        distinct.join(", ")
    );
}

/// Say why each unsafe rule that actually fired is unsafe.
///
/// At the moment of the edit, not in a config file -- the caveat is only useful
/// where the diff is.
fn report_unsafe<'a>(changed: &[Changed], rules: impl Iterator<Item = &'a rule::Rule>) {
    let fired: Vec<&str> = changed
        .iter()
        .flat_map(|c| &c.rules)
        .map(|h| h.rule.as_str())
        .collect();
    let mut said: Vec<&str> = Vec::new();
    for r in rules {
        let (Some(id), Some(why)) = (r.id.as_deref(), r.unsafe_because.as_deref()) else {
            continue;
        };
        if fired.contains(&id) && !said.contains(&id) {
            if said.is_empty() {
                println!("\nunsafe rule(s) applied:");
            }
            said.push(id);
            println!("  {id}: {why}");
        }
    }
}

/// Say which sites rest on a Sorbet signature rather than on visible code.
///
/// rwr believes a `sig` over the return type the body plainly has. That is the
/// right call -- a declared contract beats an inferred one, and `srb tc` owns
/// the disagreement -- but it means a stale signature yields a match that reads
/// like every other, so these are the sites a reviewer most needs pointed at.
/// `Verdict::detail` already appends "and no Sorbet signatures were found in
/// scope at all" to a *rejection*; this is that sentence's missing mirror.
///
/// On stderr and as its own paragraph, so the `file:line:col: text` columns
/// stay exactly what a pipe expects. `-j` carries it per match, as `via`.
fn report_signatures(findings: &[crate::engine::Finding]) {
    let resting: Vec<&crate::engine::Finding> =
        findings.iter().filter(|f| f.via.is_some()).collect();
    if resting.is_empty() {
        return;
    }
    eprintln!(
        "\n{} of {} site(s) matched because a Sorbet signature said so, not because the \
         code does (rwr believes the `sig`; `srb tc` owns the disagreement):",
        resting.len(),
        findings.len()
    );
    for f in resting {
        eprintln!("  {}:{}:{}: {}", f.file, f.line, f.col, f.text.trim_end());
    }
}

/// Print the account of what the rule could not see, grouped by class.
///
/// Grouping matters as much as the total: the classes mean different things.
/// Symbols and strings are metaprogramming reaches -- genuine blind spots.
/// Calls and definitions are usually a different method that happens to share
/// the name, which only receiver resolution can rule out.
fn report_residue(residues: &[Residue]) {
    // Printed even when the residue list is empty: a rule that accounted for
    // everything in Ruby still did not look at ERB, and a blind spot that
    // appears and vanishes with unrelated results is not a report. The caller
    // passes zero when the run makes no completeness claim at all.
    if residues.is_empty() {
        return;
    }
    let count = |c: residue::Context| residues.iter().filter(|r| r.context == c).count();
    // Name the rule when the run had one. An unlabelled block after several
    // rules fired leaves the reader to guess which one it belongs to, and a
    // real run guessed wrong.
    let mut named: Vec<&str> = residues.iter().filter_map(|r| r.rule.as_deref()).collect();
    named.sort_unstable();
    named.dedup();
    let whose = match named.as_slice() {
        [] => "this rule".to_string(),
        [one] => format!("`{one}`"),
        many => format!("{} rules ({})", many.len(), many.join(", ")),
    };
    // Every class the report can hold, so a category cannot go missing from the
    // summary while its entries sit in the list below it.
    let breakdown: Vec<String> = [
        ("symbol", residue::Context::Symbol),
        ("string", residue::Context::String),
        ("call", residue::Context::Call),
        ("definition", residue::Context::Definition),
        ("comment", residue::Context::Comment),
        ("prose", residue::Context::Prose),
        ("dynamic", residue::Context::Dynamic),
        ("instance_variable", residue::Context::InstanceVariable),
    ]
    .iter()
    .filter_map(|(label, context)| match count(*context) {
        0 => None,
        n => Some(format!("{n} {label}")),
    })
    .collect();
    eprintln!(
        "\n{} occurrence(s) {whose} could not account for ({}):",
        residues.len(),
        breakdown.join(", ")
    );
    for r in residues.iter().take(RESIDUE_DETAIL_CAP) {
        // The rule is shown per line only when several contributed, since
        // repeating one name on every line is noise.
        let tag = if named.len() > 1 {
            r.rule
                .as_deref()
                .map_or(String::new(), |id| format!("[{id}] "))
        } else {
            String::new()
        };
        eprintln!(
            "  {}{}:{}:{}: {:?}: {}",
            tag, r.file, r.line, r.col, r.context, r.text
        );
    }
    if residues.len() > RESIDUE_DETAIL_CAP {
        eprintln!("  ... and {} more.", residues.len() - RESIDUE_DETAIL_CAP);
        degradation(residues);
    }
}

/// Say plainly that an account this long is not a reviewable one, and where to
/// start with it.
///
/// The old message advised narrowing the rule, which is wrong for the case that
/// produces these volumes: a rename wants *completeness*, so narrowing it would
/// make it miss sites. Q1 asks whether this degradation is honest-and-useful or
/// a polite failure, and "here are 8,074 more, try scoping" was the latter.
fn degradation(residues: &[Residue]) {
    let count = |c: residue::Context| residues.iter().filter(|r| r.context == c).count();
    let (calls, symbols, definitions, dynamic) = (
        count(residue::Context::Call),
        count(residue::Context::Symbol),
        count(residue::Context::Definition),
        count(residue::Context::Dynamic),
    );

    eprintln!(
        "\n  This identifier is too common here for that account to be reviewed \
         one line at a time. Where to start:"
    );
    if definitions > 0 {
        eprintln!(
            "    - {definitions} definition(s): another definition of this name that \
             the rewrite did not move. Read these first -- one left behind means the \
             rewrite you just applied does not hold together."
        );
    }
    if dynamic > 0 {
        eprintln!(
            "    - {dynamic} dynamic: the name is computed at run time, so no rewrite \
             can reach it."
        );
    }
    if symbols > 0 {
        eprintln!(
            "    - {symbols} symbol(s): a method name handed to something that will \
             dispatch on it. These are the ones that break -- read them first."
        );
    }
    if calls > 0 {
        eprintln!(
            "    - {calls} call(s): the receiver did not resolve, so most of these \
             are probably other classes' methods that share the name. A Sorbet \
             `sig` on what they chain through would resolve them (D62)."
        );
    }
    eprintln!("    - `-j` emits all of them, to filter by context or path.");
}

/// One structural match, as reported.
/// What a `find` run has to say, for machine consumers.
#[derive(Debug, Serialize)]
struct Matches<'a> {
    schema: u32,
    rwr_version: &'static str,
    /// The languages whose files this run searched.
    languages: &'a [&'static str],
    matches: &'a [Found],
    /// Occurrences of the name this run could not account for.
    ///
    /// `find` used to collect these, print them, and drop them from `-j`
    /// entirely -- so the account of what a search could not see was text-only,
    /// which is principle 3's failure in the plane where an agent acts (D95).
    /// Absent when no Ruby was searched: empty would say rwr looked.
    #[serde(skip_serializing_if = "Option::is_none")]
    residue: Option<&'a [Residue]>,
    /// Files of a language present in scope that were not searched, because
    /// the pattern is not valid in it or names a Ruby method.
    not_searched: &'a [NotSearched],
    /// What this run does not compute for a language it searched -- Python
    /// residue and suppressions, so far. Absent work is named, not implied.
    not_computed: &'a [NotComputed],
    /// Files rwr declined to read as asked, and why, as on `check`.
    refused: &'a [Refused],
    /// What the directives in the searched files did, in the same fields
    /// `check` uses.
    #[serde(flatten)]
    audit: Audit<'a>,
    /// The files this run did not read, in the same fields `check` uses.
    #[serde(flatten)]
    unseen: Unseen<'a>,
    /// Present when the argument named a method rather than a shape, saying
    /// which reading was taken.
    #[serde(skip_serializing_if = "Option::is_none")]
    interpreted: Option<Interpreted>,
}

/// What a run could not see, in whichever verb's report.
///
/// Flattened into both report shapes rather than spelled out in each: `find`'s
/// document had drifted three fields behind `check`'s, and an agent reading the
/// flag the skill tells it to always use got no account of the blind spots at
/// all. Shared so the two cannot disagree again by construction.
#[derive(Debug, Serialize)]
struct Unseen<'a> {
    /// Occurrences found by text search in template files rwr cannot parse.
    /// Kept apart from `residue` because it is a weaker kind of evidence and
    /// saying so is the point.
    template_residue: &'a [Residue],
    /// Template files that got no structural read.
    templates_skipped: usize,
    /// Ruby files that did not parse, so nothing was read from them. Always
    /// present: a file rwr could not read is exactly what the account of blind
    /// spots exists to name.
    unparsed: &'a [String],
    /// Paths rwr could not open -- permissions, a dangling symlink, a file that
    /// vanished mid-walk. Apart from `unparsed` because the two are the same
    /// blind spot with opposite fixes.
    unreadable: &'a [String],
    /// Opt-in families `all` named and did not run. Additive and absent when
    /// none were skipped, so `REPORT_SCHEMA` stays where it is.
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    opt_in_skipped: &'a [&'a str],
    /// Rules held back as unsafe, which did not run (D57). Additive and absent
    /// when none were, so `REPORT_SCHEMA` stays where it is.
    #[serde(skip_serializing_if = "is_zero")]
    held_back: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// How a method designator was read, reported so the reading is never implicit.
#[derive(Debug, Serialize)]
struct Interpreted {
    /// The designator as typed.
    method: String,
    /// The method's own name.
    name: String,
    /// `instance`, `class`, or `any` when no class pins it down.
    kind: &'static str,
    /// The class it is scoped to, absent for the classless form.
    #[serde(skip_serializing_if = "Option::is_none")]
    class: Option<String>,
}

impl Interpreted {
    /// One line saying what was read, for a human.
    ///
    /// The classless form deliberately does not claim "instance": with no class
    /// to resolve against, `kind:` has nothing to compare and the rules reach
    /// explicit calls of either kind. Announcing a narrowing that did not happen
    /// would make the announcement itself the lie.
    fn line(&self) -> String {
        match (&self.class, self.kind) {
            (Some(class), "class") => format!(
                "read `{}` as the class method `{}` on {class} and its subclasses",
                self.method, self.name
            ),
            (Some(class), _) => format!(
                "read `{}` as the instance method `{}` on {class} and its subclasses",
                self.method, self.name
            ),
            (None, _) => format!(
                "read `{}` as the instance method `{}` on any class; with no class to resolve \
                 against, explicit calls of either kind match",
                self.method, self.name
            ),
        }
    }
}

impl From<&Finding> for Found {
    fn from(f: &Finding) -> Self {
        Found {
            file: f.file.clone(),
            line: f.line,
            col: f.col,
            byte_start: f.byte_start,
            byte_end: f.byte_end,
            text: f.text.clone(),
            via: f.via,
            lang: f.lang,
        }
    }
}

#[derive(Debug, Serialize)]
struct Found {
    file: String,
    line: usize,
    col: usize,
    byte_start: usize,
    byte_end: usize,
    text: String,
    /// What resolved this site's receiver, when the visible code did not.
    ///
    /// Only ever `"signature"`. rwr believes a `sig` over the return type the
    /// body plainly has, which is the right call and unverifiable here -- so
    /// the site a reviewer most needs flagged is exactly this one, and nothing
    /// used to say which it was. `Verdict::detail` already tells a *rejection*
    /// that no signatures were found in scope; this is that sentence's mirror
    /// on the accept side.
    #[serde(skip_serializing_if = "Option::is_none")]
    via: Option<&'static str>,
    /// `ruby` or `python`.
    lang: &'static str,
}

/// A finding as reported: the engine's row, and its rule's `review:` reason.
///
/// Absent on a finding that is a violation, so a document with no review rule
/// in it reads as it always did.
#[derive(Debug, Serialize)]
struct Flagged<'a> {
    #[serde(flatten)]
    finding: &'a Finding,
    #[serde(skip_serializing_if = "Option::is_none")]
    review: Option<&'a str>,
}

/// Files of a language that were in scope and not searched, and why.
///
/// Only a language with files present gets one: silence about files that
/// exist reads as "nothing there", while a note about files that do not
/// exist is noise.
#[derive(Debug, Serialize)]
struct NotSearched {
    lang: &'static str,
    files: usize,
    reason: String,
}

/// A file rwr declined to change, and why.
///
/// The text report names each on stderr; this is the same account for `-j`,
/// where an empty `changed` and exit 5 alone said nothing about where or why.
#[derive(Debug, Serialize)]
struct Refused {
    file: String,
    /// Where the refusal names a line. Absent when it names none.
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    reason: String,
}

impl Refused {
    fn new(file: &str, refusal: &crate::engine::Refusal) -> Self {
        Refused {
            file: file.to_string(),
            line: refusal.line,
            reason: refusal.reason.clone(),
        }
    }
}

/// Something the report would carry for a language and does not compute yet.
#[derive(Debug, Serialize)]
struct NotComputed {
    lang: &'static str,
    what: &'static str,
}

/// What Python `find` does not compute yet, said rather than left absent.
///
/// Suppressions are not among them: a bare pattern has no rule id for a
/// directive to name, so `find` reads none in either language (D72).
const PYTHON_NOT_COMPUTED: [NotComputed; 1] = [NotComputed {
    lang: "python",
    what: "residue",
}];

/// Why a pattern does not run in Python. Syntax that is not Python names the
/// language; a construct the matcher does not take names itself.
fn python_pattern(pattern: &str, what: &str) -> Result<python::Pattern, String> {
    python::Pattern::prepare(pattern).map_err(|e| match e {
        python::PatternError::Syntax(why) => format!("the {what} is not valid Python: {why}"),
        other => other.to_string(),
    })
}

/// Why an inline pattern and template do not run in Python, given the error
/// the Python engine gave for them, and whether it is the template rwr
/// declines for a pattern it can match -- as Python syntax or otherwise. Only
/// then are there Python sites rwr found and will not change; otherwise Python
/// files were never matched.
fn python_inline_problem(pattern: &str, template: &str, engine: &str) -> (String, bool) {
    if let Err(why) = python_pattern(pattern, "pattern") {
        return (why, false);
    }
    if !template.trim().is_empty()
        && let Err(python::PatternError::Syntax(why)) = python::Pattern::prepare(template)
    {
        return (format!("the template is not valid Python: {why}"), true);
    }
    (engine.to_string(), true)
}

fn report_not_searched(not_searched: &[NotSearched]) {
    for n in not_searched {
        let lang = if n.lang == "python" { "Python" } else { "Ruby" };
        eprintln!(
            "rwr: {} {lang} file(s) not searched -- {}",
            n.files, n.reason
        );
    }
}

fn cmd_find(
    pattern: &str,
    paths: &[String],
    langs: &[Lang],
    common: &Common,
    out: Output,
) -> ExitCode {
    let wanted = |l: Lang| langs.is_empty() || langs.contains(&l);

    // A method designator is not a shape, so it does not go through the pattern
    // path at all -- it needs the constraints, the lexical scope and the class
    // hierarchy that only the rule pipeline carries. Running the same pipeline
    // as `check` and `rewrite` is the point: a designator that meant one set of
    // sites to `find` and another to `rewrite` would make "preview, then apply"
    // worthless (D95).
    //
    // A designator only. `find` still never takes a rule *file*: once it did,
    // it and `check` would be one capability wearing two exit codes.
    // `Account#==` is designator-shaped and names a method rwr has no rule set
    // for. Falling through to the pattern path is where the silence came from:
    // `#` opens a Ruby comment, so the argument becomes the bare constant
    // `Account` and the run answers a different question at exit 0 (D99).
    // `check` and `rewrite` are refused inside `load_all`, which `find` never calls.
    if let rule::Designator::Unsupported { name } = rule::designator(pattern) {
        eprintln!(
            "rwr: {}",
            rule::RuleError::Unsupported {
                method: pattern.to_string(),
                name
            }
        );
        return Exit::Refused.into();
    }

    if rule::method_notation(pattern).is_some() {
        if wanted(Lang::Ruby) {
            return cmd_apply(
                pattern,
                paths,
                None,
                Mode::Find,
                common,
                out,
                wanted(Lang::Python),
            );
        }
        // `Account.objects` is an ordinary Python attribute, so with only
        // Python asked for it is read as one. `#` is a comment in Python too,
        // so a `#` designator can only have meant a Ruby method.
        if pattern.contains('#') {
            eprintln!(
                "rwr: `{pattern}` names a Ruby method, and --lang python searches only Python \
                 -- give a Python expression"
            );
            return Exit::Refused.into();
        }
    }

    // Each language prepares the pattern its own way (D132); `None` when the
    // language is not asked for.
    let ruby_pattern: Option<Result<prepare::Prepared, String>> = wanted(Lang::Ruby).then(|| {
        let prepared = prepare::prepare(pattern).map_err(|e| e.to_string())?;
        let single = {
            let parsed = ruby_prism::parse(prepared.source.as_bytes());
            matcher::pattern_root(&parsed.node()).is_some()
        };
        if !single {
            return Err("a pattern must be a single expression".to_string());
        }
        Ok(prepared)
    });
    let python_pattern: Option<Result<python::Pattern, String>> =
        wanted(Lang::Python).then(|| python_pattern(pattern, "pattern"));

    let (scoped, named) = match targets(paths, common) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("rwr: {e}");
            return Exit::Error.into();
        }
    };
    let changed = match named {
        Some(c) => Some(c),
        None => match common.changed(&scope_start(&scoped, common)) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("rwr: {e}");
                return Exit::Error.into();
            }
        },
    };

    let walked = profile::span_noted(
        "walk",
        || {
            let walked = source::walk_all(&scoped, common.include_vendored);
            source::Walked {
                ruby: only_changed(walked.ruby, changed.as_ref()),
                templates: only_changed(walked.templates, changed.as_ref()),
                python: only_changed(walked.python, changed.as_ref()),
            }
        },
        |w| {
            let python = if w.python.is_empty() {
                String::new()
            } else {
                format!(", {} Python file(s)", w.python.len())
            };
            format!(
                "{} files, {} template(s){python}",
                w.ruby.len(),
                w.templates.len()
            )
        },
    );

    // Which wanted languages have files here. With none, the first wanted one
    // stands in: an invalid pattern over an empty scope is still a pattern
    // error, and a valid one searches nothing and says so with exit 1.
    let has_files = |l: Lang| match l {
        Lang::Ruby => !walked.ruby.is_empty() || !walked.templates.is_empty(),
        Lang::Python => !walked.python.is_empty(),
    };
    let nothing = ![Lang::Ruby, Lang::Python]
        .into_iter()
        .any(|l| wanted(l) && has_files(l));
    let present = |l: Lang| {
        wanted(l) && (has_files(l) || (nothing && (l == Lang::Ruby || !wanted(Lang::Ruby))))
    };
    let ruby_ready = ruby_pattern.as_ref().and_then(|p| p.as_ref().ok());
    let python_ready = python_pattern.as_ref().and_then(|p| p.as_ref().ok());
    let run_ruby = present(Lang::Ruby) && ruby_ready.is_some();
    let run_python = present(Lang::Python) && python_ready.is_some();

    let errors = [
        (
            Lang::Ruby,
            ruby_pattern.as_ref().and_then(|p| p.as_ref().err()),
        ),
        (
            Lang::Python,
            python_pattern.as_ref().and_then(|p| p.as_ref().err()),
        ),
    ];
    if !run_ruby && !run_python {
        for (lang, error) in errors {
            if let Some(e) = error
                && present(lang)
            {
                eprintln!("rwr: {e}");
            }
        }
        return Exit::PatternError.into();
    }
    let not_searched: Vec<NotSearched> = errors
        .iter()
        .filter(|(lang, _)| present(*lang))
        .filter_map(|(lang, error)| {
            let e = (*error)?;
            Some(NotSearched {
                lang: lang.as_str(),
                files: match lang {
                    Lang::Ruby => walked.ruby.len() + walked.templates.len(),
                    Lang::Python => walked.python.len(),
                },
                reason: e.clone(),
            })
        })
        .collect();

    let ruby = match ruby_ready.filter(|_| run_ruby) {
        Some(prepared) => scan_ruby(
            pattern,
            prepared,
            &walked.ruby,
            &walked.templates,
            changed.as_ref(),
        ),
        None => RubyScan::default(),
    };
    let python = match python_ready.filter(|_| run_python) {
        Some(p) => scan_python(p, &walked.python, changed.as_ref()),
        None => PythonScan::default(),
    };

    let mut found = ruby.found;
    found.extend(python.found);
    found.sort_by(|a, b| (&a.file, a.line, a.col).cmp(&(&b.file, b.line, b.col)));
    let mut unreadable = ruby.unreadable;
    unreadable.extend(python.unreadable);
    unreadable.sort();

    let languages: Vec<&'static str> = [(Lang::Ruby, run_ruby), (Lang::Python, run_python)]
        .iter()
        .filter(|(_, ran)| *ran)
        .map(|(l, _)| l.as_str())
        .collect();
    let python_searched = run_python && !walked.python.is_empty();
    let not_computed: &[NotComputed] = if python_searched {
        &PYTHON_NOT_COMPUTED
    } else {
        &[]
    };

    match out {
        Output::Text => {
            for f in &found {
                println!("{}:{}:{}: {}", f.file, f.line, f.col, f.text);
            }
            report_unread(&ruby.unparsed, &unreadable);
            report_unparsed(&python.unparsed, "Python");
            report_residue(&ruby.residues);
            report_text_residue(
                &ruby.template_residue,
                ruby.templates_skipped,
                ruby.text_searched,
            );
            report_not_searched(&not_searched);
            if python_searched {
                eprintln!(
                    "rwr: Python support is experimental -- residue is not computed for Python \
                     files"
                );
            }
        }
        _ => {
            let mut unparsed = ruby.unparsed;
            unparsed.extend(python.unparsed);
            unparsed.sort();
            // One document under both flags, `-J` being the same thing on one
            // line. `-J` used to emit bare match rows, which had nowhere to put
            // residue or the unread files -- so the account of blind spots
            // vanished for anyone who chose the stream, and the tool's central
            // promise held or not depending on a flag.
            let emitted = {
                emit_document(
                    out,
                    &Matches {
                        schema: REPORT_SCHEMA,
                        rwr_version: env!("CARGO_PKG_VERSION"),
                        languages: &languages,
                        matches: &found,
                        residue: run_ruby.then_some(ruby.residues.as_slice()),
                        not_searched: &not_searched,
                        not_computed,
                        refused: &[],
                        // A directive names a rule id and a bare pattern has
                        // none, so this path reads no directives at all.
                        audit: Audit {
                            suppressed: &[],
                            stale_suppressions: &[],
                            unknown_suppressions: &[],
                            malformed_directives: &[],
                            template_directives: &[],
                        },
                        unseen: Unseen {
                            template_residue: &ruby.template_residue,
                            templates_skipped: ruby.templates_skipped,
                            unparsed: &unparsed,
                            unreadable: &unreadable,
                            opt_in_skipped: &[],
                            held_back: 0,
                        },
                        // A bare pattern names a shape, so there is no reading
                        // to disclose.
                        interpreted: None,
                    },
                )
            };
            if emitted.is_some() {
                return Exit::Error.into();
            }
        }
    }

    profile::report();
    if found.is_empty() {
        Exit::Negative.into()
    } else {
        Exit::Ok.into()
    }
}

/// What the Ruby half of a `find` run produced.
#[derive(Default)]
struct RubyScan {
    found: Vec<Found>,
    residues: Vec<Residue>,
    unparsed: Vec<String>,
    unreadable: Vec<String>,
    template_residue: Vec<Residue>,
    templates_skipped: usize,
    /// Whether the skipped templates were searched by text.
    text_searched: bool,
}

fn scan_ruby(
    pattern: &str,
    prepared: &prepare::Prepared,
    files: &[std::path::PathBuf],
    templates: &[std::path::PathBuf],
    changed: Option<&crate::diff::Changed>,
) -> RubyScan {
    // Residue is collected across the parallel walk, so it needs a shared sink.
    let residues: std::sync::Mutex<Vec<Residue>> = std::sync::Mutex::new(Vec::new());

    // Literals the pattern requires, so a file that cannot contribute is never
    // parsed. This is what keeps the cost proportional to how many files
    // mention the identifier rather than to repository size.
    let required_literals = prefilter::required(pattern);
    let anchors_for_filter: Vec<Vec<u8>> = {
        let parsed = ruby_prism::parse(prepared.source.as_bytes());
        matcher::pattern_root(&parsed.node())
            .map(|root| residue::anchors(&root, prepared, &Default::default()))
            .unwrap_or_default()
    };
    let filter = prefilter::Filter::new(&required_literals, &anchors_for_filter);
    let skipped = std::sync::atomic::AtomicUsize::new(0);
    // A file rwr never read is a blind spot, and blind spots are reported
    // unconditionally -- on this path they used to vanish with the run still
    // exiting 0, which reads as "searched, nothing there".
    let unparsed: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let unreadable: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    let scanning = profile::now();
    let mut found: Vec<Found> = files
        .par_iter()
        .flat_map_iter(|path| {
            let Ok(src) = std::fs::read(path) else {
                note(&unreadable, path);
                return Vec::new().into_iter();
            };
            if !filter.may_contribute(&src) {
                skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Vec::new().into_iter();
            }
            let parsed = ruby_prism::parse(&src);
            // An unparseable file is reported and skipped, never guessed at.
            if parsed.errors().count() > 0 {
                note(&unparsed, path);
                return Vec::new().into_iter();
            }
            // Prism nodes are not Sync, so the pattern tree cannot be shared
            // across threads. Reparsing it per file costs microseconds against
            // a file parse and keeps the walk parallel.
            let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
            let p_node = p_parsed.node();
            let Some(p_root) = matcher::pattern_root(&p_node) else {
                return Vec::new().into_iter();
            };
            let mut hits = matcher::search(
                &p_root,
                &parsed.node(),
                prepared,
                &matcher::Criteria::none(),
            );
            if let Some(changed) = changed {
                let absolute = path.canonicalize().unwrap_or_else(|_| path.clone());
                hits.retain(|m| {
                    let (start, end) = rewrite::effective_range(&m.node);
                    let (first, _) = source::line_col(&src, start);
                    let (last, _) = source::line_col(&src, end);
                    changed.touches(&absolute, first, last)
                });
            }

            // The account of what the rule could not see (D7). Name-anchored
            // rules only: a pattern with no literal identifier has nothing to
            // track, and reports nothing.
            // Deliberately *not* scoped to files containing a match. That
            // heuristic was tried and removes the best signal: declarations
            // like `attr_accessor :autoload_paths` and `def autoload_paths`
            // live in files that declare rather than call, so they have no
            // match to co-locate with. Correct scoping needs to know which
            // class the anchor belongs to -- which is receiver resolution, and
            // therefore Phase 2.
            let anchors = residue::anchors(&p_root, prepared, &Default::default());
            if !anchors.is_empty() {
                let matched: Vec<(usize, usize)> = hits
                    .iter()
                    .map(|m| {
                        let l = m.node.location();
                        (l.start_offset(), l.end_offset())
                    })
                    .collect();
                // Unscoped, because a *pattern* names a shape and no class.
                // A designator does name one, and gets receiver-qualified
                // residue for it -- but it never reaches here: it routes to the
                // rule pipeline above rather than through the pattern path.
                let extra = residue::find(&parsed.node(), &anchors, &matched, &src);
                if let Ok(mut sink) = residues.lock() {
                    sink.extend(extra.into_iter().map(|o| {
                        let (line, col) = source::line_col(&src, o.byte_start);
                        Residue {
                            file: path.display().to_string(),
                            line,
                            col,
                            context: o.context,
                            // `find` takes a bare pattern, which has no rule id.
                            rule: None,
                            text: source::line_at(&src, o.byte_start),
                        }
                    }));
                }
            }

            let comments = source::comment_ranges(&parsed);
            hits.iter()
                .map(|m| {
                    let loc = m.node.location();
                    let (line, col) = source::line_col(&src, loc.start_offset());
                    Found {
                        file: path.display().to_string(),
                        line,
                        col,
                        byte_start: loc.start_offset(),
                        byte_end: loc.end_offset(),
                        text: source::span_text_without(
                            &src,
                            loc.start_offset(),
                            loc.end_offset(),
                            Some(&comments),
                        ),
                        // A bare pattern runs with `Criteria::none()`, so no
                        // signature can have contributed to it.
                        via: None,
                        lang: "ruby",
                    }
                })
                .collect::<Vec<_>>()
                .into_iter()
        })
        .collect();

    found.sort_by(|a, b| (&a.file, a.line, a.col).cmp(&(&b.file, b.line, b.col)));

    let mut unparsed = unparsed.into_inner().unwrap_or_default();
    unparsed.sort();
    let mut unreadable = unreadable.into_inner().unwrap_or_default();
    unreadable.sort();

    profile::mark("scan", scanning, || {
        let skipped = skipped.load(std::sync::atomic::Ordering::Relaxed);
        // `parsed` once counted every file the prefilter kept, including the
        // ones that never parsed -- the one surface an engineer reads to
        // sanity-check a run, asserting something false.
        format!(
            "{} matches, {} parsed, {} skipped, {} unparsed, {} unreadable",
            found.len(),
            files.len() - skipped - unparsed.len() - unreadable.len(),
            skipped,
            unparsed.len(),
            unreadable.len()
        )
    });

    let mut residues = residues.into_inner().unwrap_or_default();

    // An ERB template whose tags stitch into Ruby is searched as `.rb` is, and
    // reported in its own coordinates (D65).
    let read: Vec<(String, Vec<Found>, Vec<Residue>)> = templates
        .par_iter()
        .filter_map(|path| search_template(path, prepared, &filter, changed))
        .collect();
    let parsed: std::collections::HashSet<&str> =
        read.iter().map(|(file, _, _)| file.as_str()).collect();

    // The rest get the text fallback `check` gives them: weaker evidence,
    // marked as weaker.
    let tagged: Vec<(Option<String>, Vec<u8>)> = anchors_for_filter
        .iter()
        // A bare pattern has no rule id to attribute an occurrence to.
        .map(|a| (None, a.clone()))
        .collect();
    let template_residue = text_residue(templates, &tagged, &parsed);
    let templates_skipped = templates.len() - parsed.len();
    for (_, matches, left) in read {
        found.extend(matches);
        residues.extend(left);
    }
    found.sort_by(|a, b| (&a.file, a.line, a.col).cmp(&(&b.file, b.line, b.col)));
    residues.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));

    RubyScan {
        found,
        residues,
        unparsed,
        unreadable,
        template_residue,
        templates_skipped,
        text_searched: !tagged.is_empty(),
    }
}

/// One ERB template searched for a bare pattern: its matches and residue in
/// template coordinates, or `None` when it is not read and falls back to text.
fn search_template(
    path: &std::path::Path,
    prepared: &prepare::Prepared,
    filter: &prefilter::Filter,
    changed: Option<&crate::diff::Changed>,
) -> Option<(String, Vec<Found>, Vec<Residue>)> {
    if !crate::erb::is_erb(path) {
        return None;
    }
    let source = source::open(path);
    let template = source.bytes();
    let translated = crate::erb::translate(template)?;
    let parsed = ruby_prism::parse(&translated.ruby);
    if parsed.errors().count() > 0 {
        return None;
    }
    let file = path.display().to_string();
    if !filter.may_contribute(&translated.ruby) {
        return Some((file, Vec::new(), Vec::new()));
    }
    let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
    let p_node = p_parsed.node();
    let p_root = matcher::pattern_root(&p_node)?;
    let mut hits = matcher::search(
        &p_root,
        &parsed.node(),
        prepared,
        &matcher::Criteria::none(),
    );
    // Each kept hit beside its place in the template.
    let absolute = changed.map(|_| path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
    let mut placed = Vec::with_capacity(hits.len());
    hits.retain(|m| {
        let (start, end) = rewrite::effective_range(&m.node);
        // Every end of a node sits in a tag, so this maps.
        let Some((s, e)) = translated.place(start, end) else {
            return false;
        };
        if let (Some(changed), Some(absolute)) = (changed, absolute.as_deref()) {
            let first = source::line_col(template, s).0;
            let last = source::line_col(template, e).0;
            if !changed.touches(absolute, first, last) {
                return false;
            }
        }
        placed.push((start, end, s, e));
        true
    });

    let anchors = residue::anchors(&p_root, prepared, &Default::default());
    let matched: Vec<(usize, usize)> = placed.iter().map(|&(s, e, _, _)| (s, e)).collect();
    let left = residue::find(&parsed.node(), &anchors, &matched, &translated.ruby)
        .into_iter()
        .filter_map(|o| {
            let at = crate::erb::template_offset(&translated, o.byte_start)?;
            let (line, col) = source::line_col(template, at);
            Some(Residue {
                file: file.clone(),
                line,
                col,
                context: o.context,
                rule: None,
                text: source::line_at(template, at),
            })
        })
        .collect();

    let comments = source::comment_ranges(&parsed);
    let found = placed
        .into_iter()
        .map(|(start, end, s, e)| {
            let (line, col) = source::line_col(template, s);
            Found {
                file: file.clone(),
                line,
                col,
                byte_start: s,
                byte_end: e,
                text: source::span_text_without(&translated.ruby, start, end, Some(&comments)),
                via: None,
                lang: "ruby",
            }
        })
        .collect();
    Some((file, found, left))
}

/// A Python source's comments, as byte ranges in order. Empty for a file that
/// does not parse, which `find` has already parsed and so never passes here.
fn python_comments(src: &[u8]) -> Vec<std::ops::Range<usize>> {
    let Ok(text) = std::str::from_utf8(src) else {
        return Vec::new();
    };
    let Ok(parsed) = ruff_python_parser::parse_module(text) else {
        return Vec::new();
    };
    crate::python::comment_ranges(&parsed)
}

/// What the Python half of a `find` run produced.
#[derive(Default)]
struct PythonScan {
    found: Vec<Found>,
    unparsed: Vec<String>,
    unreadable: Vec<String>,
}

/// The Python counterpart of `scan_ruby`: a deliberate copy, not a shared
/// abstraction, until both exist long enough to show what they share (D132).
fn scan_python(
    pattern: &python::Pattern,
    files: &[std::path::PathBuf],
    changed: Option<&crate::diff::Changed>,
) -> PythonScan {
    let unparsed: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let unreadable: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let scanning = profile::now();
    let found: Vec<Found> = files
        .par_iter()
        .flat_map_iter(|path| {
            let Ok(src) = std::fs::read(path) else {
                note(&unreadable, path);
                return Vec::new().into_iter();
            };
            let Ok(mut hits) = python::find(pattern, &src) else {
                note(&unparsed, path);
                return Vec::new().into_iter();
            };
            if let Some(changed) = changed {
                let absolute = path.canonicalize().unwrap_or_else(|_| path.clone());
                hits.retain(|r| {
                    let (first, _) = source::line_col(&src, r.start);
                    let (last, _) = source::line_col(&src, r.end);
                    changed.touches(&absolute, first, last)
                });
            }
            // Tokenized again only for a file with a site a comment could be in.
            let comments = hits
                .iter()
                .any(|r| src[r.clone()].contains(&b'#'))
                .then(|| python_comments(&src));
            hits.into_iter()
                .map(|r| {
                    let (line, col) = source::line_col(&src, r.start);
                    Found {
                        file: path.display().to_string(),
                        line,
                        col,
                        byte_start: r.start,
                        byte_end: r.end,
                        text: source::span_text_without(&src, r.start, r.end, comments.as_deref()),
                        via: None,
                        lang: "python",
                    }
                })
                .collect::<Vec<_>>()
                .into_iter()
        })
        .collect();

    let mut unparsed = unparsed.into_inner().unwrap_or_default();
    unparsed.sort();
    let mut unreadable = unreadable.into_inner().unwrap_or_default();
    unreadable.sort();
    profile::mark("scan python", scanning, || {
        format!(
            "{} matches, {} files, {} unparsed, {} unreadable",
            found.len(),
            files.len(),
            unparsed.len(),
            unreadable.len()
        )
    });
    PythonScan {
        found,
        unparsed,
        unreadable,
    }
}

/// A file rwr would change, or did.
#[derive(Debug, Serialize, Clone)]
struct Changed {
    file: String,
    /// Matched locations changed -- not edits. One site can take several edits
    /// when the rewrite changes shape, and a reader counts sites in the diff.
    sites: usize,
    /// Which rules of the set accounted for those edits. Empty for the inline
    /// `-r` form, which has no rule to name, so a one-pattern run's output is
    /// unchanged.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rules: Vec<RuleHits>,
    /// Where each of those sites is. A count answers "how much" and a location
    /// answers "where" -- and everything downstream of this report, from a CI
    /// annotation to a review suggestion, needs the second.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    at: Vec<crate::engine::Rewrite>,
}

/// The output contract's version, bumped when the shape changes.
///
/// Paired with `rwr_version` for the same reason `rwr-phase0` carries both: a
/// consumer needs to know what produced a document it is parsing, and the
/// schema number is what it can branch on without a version comparison.
///
/// 1 was a bare array of changed files, with no account of residue at all.
/// 6 is the first where every verb answers the same question the same way:
/// `find` carries the blind-spot and suppression accounting `check` had, `-J`
/// is one document rather than a row stream, and both documents gained
/// `unreadable` and `unknown_suppressions`.
/// 7 searches Python as well: every `find` row carries `lang`, and the document
/// says which `languages` it searched, what it did `not_searched`, and what it
/// has `not_computed`.
/// 8 gives `check` and `rewrite` the same three fields, since they run Python
/// rules and infer an inline pattern's language; findings carry `lang`.
/// 9 carries every refusal: `refused` lists `{file, line, reason}` on every
/// verb, where only stderr named a refused file before.
const REPORT_SCHEMA: u32 = 9;

/// Everything a `check` or `rewrite` run has to say, for machine consumers.
///
/// A single object rather than a bare array of changes: the changes alone are
/// only half the answer, and the half that shipped without the other was the
/// half that flatters the tool.
#[derive(Debug, Serialize)]
struct Report<'a> {
    schema: u32,
    rwr_version: &'static str,
    changed: &'a [Changed],
    /// Matches of rules that propose no edit -- lints rather than rewrites.
    findings: &'a [Flagged<'a>],
    /// Occurrences the rule could not account for.
    ///
    /// Three states, because an empty list would otherwise mean two opposite
    /// things. Present with entries: these need a human. Present and empty:
    /// rwr moved a name and found nothing left over. **Absent**: this rule set
    /// moves no name (D7), so there is nothing it could be incomplete about --
    /// the question does not apply rather than being answered.
    ///
    /// A consumer that reads absent as empty concludes "nothing to review",
    /// which is right; only one asking whether a *rename* is complete needs the
    /// difference, and that one checks.
    #[serde(skip_serializing_if = "Option::is_none")]
    residue: Option<&'a [Residue]>,
    /// Why candidates were declined. Present only under `-e` -- absent means
    /// nobody asked, not that nothing was declined.
    #[serde(skip_serializing_if = "Option::is_none")]
    rejections: Option<&'a [Rejection]>,
    /// Sites whose write reached past the lines the scope named. Absent when
    /// none did, which is every unscoped run -- additive, so the schema number
    /// is unchanged and a consumer that has never seen the field reads the same
    /// document it always did.
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    wrote_beyond_scope: &'a [crate::engine::Widened],
    /// The languages whose files this run searched, as on `find`.
    languages: &'a [&'static str],
    /// Files of a language present in scope that were not searched, and why.
    not_searched: &'a [NotSearched],
    /// What this run does not compute for a language it searched.
    not_computed: &'a [NotComputed],
    /// Files rwr declined to change, and why. Every one of them sets exit 5.
    refused: &'a [Refused],
    #[serde(flatten)]
    audit: Audit<'a>,
    #[serde(flatten)]
    unseen: Unseen<'a>,
}

/// What the `# rwr:ignore` directives in the searched files did.
///
/// Shared for the reason `Unseen` is: `find` printed all four of these in text
/// and carried one of them into `-j`, which is the drift this changeset exists
/// to close rather than repeat.
#[derive(Debug, Serialize)]
struct Audit<'a> {
    /// Findings a suppression accepted. Always present: a run that silenced
    /// something must say so in the machine-readable output too, or an agent
    /// reads a clean tree. `find` carries them for a second reason -- a
    /// suppression means "do not act" and `find` does not act, so dropping one
    /// would remove a real call site from the answer to "where is this method".
    suppressed: &'a [crate::suppress::Suppressed],
    /// Suppressions with nothing left to accept.
    stale_suppressions: &'a [crate::suppress::Stale],
    /// Suppressions naming a rule this run does not have. Apart from
    /// `stale_suppressions` because rwr established nothing about the finding
    /// they meant to accept -- only that they accepted it nowhere.
    unknown_suppressions: &'a [crate::suppress::Unknown],
    /// Directives naming no rule.
    malformed_directives: &'a [crate::suppress::Malformed],
    /// Markers in a template that honour nothing: outside an ERB comment, or
    /// in a template rwr does not parse. Additive
    /// and absent when there are none, so `REPORT_SCHEMA` stays where it is and
    /// a consumer that has never seen it reads the document it always did.
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    template_directives: &'a [crate::suppress::InTemplate],
}

/// What running the rules over one template produced.
struct TemplateOutcome {
    file: String,
    sites: usize,
    /// Sites per rule, positionally, as `Scanned::by_rule`.
    by_rule: Vec<usize>,
    /// Why an edit could not be made. The `.rb` path reports a refusal and
    /// exits 5; this path used to `continue` past both a plan refusal and a
    /// cross-tag splice refusal, which is the one thing rwr promises never to
    /// do (principle 2, and the failure DESIGN.md names ast-grep for).
    refusal: Option<crate::engine::Refusal>,
    rewritten: Option<Vec<u8>>,
    /// Matches a wider edit covered, which a rerun reaches (D15).
    deferred: usize,
    residue: Vec<Residue>,
    flagged: Vec<Finding>,
    widened: Vec<crate::engine::Widened>,
    suppressed: Vec<crate::suppress::Suppressed>,
    stale: Vec<crate::suppress::Stale>,
    unknown: Vec<crate::suppress::Unknown>,
    malformed: Vec<crate::suppress::Malformed>,
    rejections: Vec<crate::engine::Rejection>,
    /// Where the markers it read as directives sit, so they are not also
    /// reported as unhonoured.
    markers: Vec<usize>,
}

/// One rule's share of a file's edits.
#[derive(Debug, Serialize, Clone)]
struct RuleHits {
    rule: String,
    sites: usize,
}

/// `check` and `rewrite` differ only in whether they write and in how their
/// exit codes read -- the verb carries the mode (D29) and the polarity (D22).
#[allow(clippy::too_many_lines)]
/// Whether an argument that named no rule reads as a pattern: punctuation no
/// rule name or path carries.
fn looks_like_pattern(arg: &str) -> bool {
    arg.contains(['$', '(', ')', '[', ']', '{', '}', ' '])
}

/// Which verb is driving the shared pipeline.
///
/// The three verbs run the *same* engine over the same rules; what differs is
/// what they do with the result and which way their exit code points. Keeping
/// that the only difference is what stops `find` drifting into a second
/// implementation of matching -- and a designator has to mean the same thing
/// under all three, or "preview then apply" stops being a guarantee.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Observation. Exit 0 when there are sites, 1 when there are none.
    Find,
    /// Enforcement. Exit 1 when there is work to do, so a gate can act on it.
    Check,
    /// Writes.
    Rewrite,
}

fn cmd_apply(
    rule_arg: &str,
    paths: &[String],
    replace: Option<&str>,
    mode: Mode,
    common: &Common,
    out: Output,
    // Whether Python files count as in scope: false only under `find --lang
    // ruby`, where a language not asked for is never mentioned.
    python_in_scope: bool,
) -> ExitCode {
    let write = mode == Mode::Rewrite;
    // The reading taken, when the argument named a method rather than a shape.
    // Announced rather than assumed: `Account.display_name` is also a valid
    // pattern, and a result set that silently answered a different question
    // than the one typed is the failure this whole notation exists to avoid.
    // Same refusal `cmd_find` makes, so one argument gets one answer whichever
    // verb reads it. `load_all` refuses these too, but at `PatternError`; an
    // operator designator is well formed and names a method rwr will not guess
    // at, which is what `Refused` means here (D99).
    if let rule::Designator::Unsupported { name } = rule::designator(rule_arg) {
        eprintln!(
            "rwr: {}",
            rule::RuleError::Unsupported {
                method: rule_arg.to_string(),
                name
            }
        );
        return Exit::Refused.into();
    }

    let designator = rule::method_notation(rule_arg).map(|m| {
        let (class, name, kind) = m.parts_for_report();
        Interpreted {
            method: rule_arg.to_string(),
            name,
            kind,
            class,
        }
    });
    let (scoped, named) = match targets(paths, common) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("rwr: {e}");
            return Exit::Error.into();
        }
    };
    let changed = match named {
        Some(c) => Some(c),
        None => match common.changed(&scope_start(&scoped, common)) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("rwr: {e}");
                return Exit::Error.into();
            }
        },
    };

    // Deleting a *method* is not a rename, and rwr does not have an opinion on
    // what it would mean: removing a definition while its call sites stand is a
    // NoMethodError, and removing the call sites changes what the program does.
    // Left alone this renamed the method to the empty string, which built
    // templates like `def (*$P)` that match nothing -- so it exited 0 having
    // done nothing, under both `check` and `rewrite`.
    if rule::method_notation(rule_arg).is_some() && replace.is_some_and(str::is_empty) {
        eprintln!("rwr: `{rule_arg}` names a method, and a method cannot be deleted as one");
        eprintln!("  its definition and its call sites go separately, and rwr will not guess");
        eprintln!("  to rename it:  rwr rewrite '{rule_arg}' -r <new_name>");
        eprintln!("  to delete a definition:  rwr rewrite 'def display_name($A); $B; end' -d");
        return Exit::Refused.into();
    }

    // A method designator names a method but not a new name for it, so there is
    // nothing to write. Refusing beats the alternative this replaced: `rewrite`
    // reported the method's sites and exited 0 having changed nothing, which is
    // the "clean run, wrong amount of work" failure in miniature.
    if write && rule::method_notation(rule_arg).is_some() && replace.is_none() {
        eprintln!("rwr: `{rule_arg}` names a method but not a new name for it");
        eprintln!("  to rename it:  rwr rewrite '{rule_arg}' -r <new_name>");
        eprintln!("  to see its sites unchanged:  rwr check '{rule_arg}'");
        return Exit::Refused.into();
    }

    // Said only once the argument is going to be acted on: a reading disclosed
    // and then refused in the next breath is noise, not disclosure.
    if let (Some(read), Output::Text) = (&designator, out) {
        eprintln!("rwr: {}", read.line());
    }

    let rules = match rule::load_all(rule_arg, replace) {
        Ok(r) => r,
        // A pattern given without its template is not a misspelt rule name, and
        // listing the built-ins answers a question nobody asked.
        Err(rule::RuleError::NoSuchRule { .. })
            if mode != Mode::Find && looks_like_pattern(rule_arg) =>
        {
            let verb = if write { "rewrite" } else { "check" };
            eprintln!("rwr: `{rule_arg}` is a pattern, and `{verb}` needs a template for it");
            eprintln!("  rwr {verb} '{rule_arg}' -r '<template>'");
            eprintln!("  to see its sites:  rwr find '{rule_arg}'");
            return Exit::PatternError.into();
        }
        Err(e) => {
            eprintln!("rwr: {e}");
            return Exit::PatternError.into();
        }
    };

    // `all` names an opt-in family rather than running it.
    let (rules, opt_in): (Vec<rule::Rule>, Vec<rule::Rule>) =
        rules.into_iter().partition(|r| r.opt_in.is_none());
    let mut opt_in_skipped: Vec<&str> = opt_in.iter().filter_map(|r| r.opt_in.as_deref()).collect();
    opt_in_skipped.dedup();
    for family in &opt_in_skipped {
        eprintln!("rwr: `{family}` is opt-in and not part of `all`; name it to run it");
    }

    // Rules that can change behaviour are held back unless asked for -- and the
    // holding back is *reported*, because a zero that means "not run" reads
    // exactly like a zero that means "already clean" (D57).
    let (rules, held): (Vec<rule::Rule>, Vec<rule::Rule>) = if common.unsafe_rules {
        (rules, Vec::new())
    } else {
        rules.into_iter().partition(|r| r.unsafe_because.is_none())
    };
    if !held.is_empty() {
        // The count is unconditional -- a rule that did not run must never look
        // like a rule that found nothing. The reasons are not: six lines of
        // stderr on every pre-commit run is how a report trains people to stop
        // reading it, which is the failure DESIGN.md names Semgrep for.
        eprintln!(
            "rwr: {} rule(s) held back as unsafe; --unsafe to include them{}",
            held.len(),
            if common.explain { ":" } else { ", -e for why" }
        );
        if common.explain {
            for r in &held {
                eprintln!(
                    "  {}: {}",
                    r.id.as_deref().unwrap_or("(unnamed)"),
                    r.unsafe_because.as_deref().unwrap_or_default()
                );
            }
        }
    }
    // Some rewrites emit syntax an older Ruby cannot parse, and `verify` cannot
    // catch it: Prism parses modern Ruby, so the output is valid there (Q6).
    let target = match common.ruby.as_deref() {
        Some(text) => match crate::ruby::Version::parse(text) {
            Some(version) => Some(crate::ruby::Detected {
                version,
                source: "--ruby".to_string(),
            }),
            None => {
                eprintln!("rwr: --ruby wants a version like 3.1, not {text:?}");
                return Exit::Error.into();
            }
        },
        None => crate::ruby::detect(&scope_start(&scoped, common)),
    };

    // Checked before the gate below, which would otherwise read an unparseable
    // version as "too new" and hold the rule back with a misleading reason.
    for r in &rules {
        if let Some(text) = &r.ruby
            && crate::ruby::Version::parse(text).is_none()
        {
            eprintln!(
                "rwr: {}: `ruby: {text}` is not a version like 3.1",
                r.id.as_deref().unwrap_or("rule")
            );
            return Exit::PatternError.into();
        }
    }

    let (rules, too_new): (Vec<rule::Rule>, Vec<rule::Rule>) =
        rules.into_iter().partition(|r| match &r.ruby {
            None => true,
            Some(floor) => match (&target, crate::ruby::Version::parse(floor)) {
                (Some(t), Some(f)) => t.version >= f,
                // An undetected version is not permission to assume the newest.
                _ => false,
            },
        });
    if !too_new.is_empty() {
        let more = if common.explain {
            ":"
        } else {
            ", -e for which"
        };
        match &target {
            Some(t) => eprintln!(
                "rwr: {} rule(s) need a newer Ruby than {} (from {}){more}",
                too_new.len(),
                t.version,
                t.source
            ),
            None => eprintln!(
                "rwr: {} rule(s) declare a Ruby version and none was detected; \
                 pass --ruby X.Y or add a .ruby-version{more}",
                too_new.len()
            ),
        }
        if common.explain {
            for r in &too_new {
                eprintln!(
                    "  {}: needs {}",
                    r.id.as_deref().unwrap_or("(unnamed)"),
                    r.ruby.as_deref().unwrap_or_default()
                );
            }
        }
    }

    if rules.is_empty() {
        if held.is_empty() && too_new.is_empty() && opt_in_skipped.is_empty() {
            eprintln!("rwr: the rule set has no rules to run");
        }
        // Nothing ran, which `-j`/`-J` still answer with a document: a
        // consumer gets the held-back count rather than nothing at all (D57).
        let audit = Audit {
            suppressed: &[],
            stale_suppressions: &[],
            unknown_suppressions: &[],
            malformed_directives: &[],
            template_directives: &[],
        };
        let unseen = Unseen {
            template_residue: &[],
            templates_skipped: 0,
            unparsed: &[],
            unreadable: &[],
            opt_in_skipped: &opt_in_skipped,
            held_back: held.len(),
        };
        let emitted = if mode == Mode::Find {
            emit_document(
                out,
                &Matches {
                    schema: REPORT_SCHEMA,
                    rwr_version: env!("CARGO_PKG_VERSION"),
                    languages: &[],
                    matches: &[],
                    residue: None,
                    not_searched: &[],
                    not_computed: &[],
                    refused: &[],
                    audit,
                    unseen,
                    interpreted: designator,
                },
            )
        } else {
            emit_document(
                out,
                &Report {
                    schema: REPORT_SCHEMA,
                    rwr_version: env!("CARGO_PKG_VERSION"),
                    changed: &[],
                    findings: &[],
                    residue: None,
                    rejections: common.explain.then_some(&[]),
                    wrote_beyond_scope: &[],
                    languages: &[],
                    not_searched: &[],
                    not_computed: &[],
                    refused: &[],
                    audit,
                    unseen,
                },
            )
        };
        return emitted.unwrap_or_else(|| Exit::Ok.into());
    }
    // A rule with no `rewrite:` is a *finding*: it flags a shape for a human
    // without proposing an edit. Some things are worth surfacing and not worth
    // rewriting -- `.size` on a relation means one thing loaded and another
    // not, and only the caller knows which was meant.
    //
    // There is deliberately no attempt to tell a lint from a forgotten
    // template. Nothing distinguishes them in the file, and the output says
    // "no edit proposed" plainly enough that a missing `rewrite:` announces
    // itself. A bare pattern with no `-r` never reaches here: it is not a path,
    // so it fails to resolve as a rule at all.
    // Each language runs its own rules over its own files (D132). An inline
    // pattern belongs to neither, so like `find` it runs wherever it is valid:
    // one rule per language, and a language it is not valid in is reported as
    // not searched -- but only when that language has files here.
    let inline = replace.is_some() && designator.is_none();
    let (python_rules, rules): (Vec<rule::Rule>, Vec<rule::Rule>) = if inline {
        let python = rules
            .iter()
            .map(|r| rule::Rule {
                pattern: r.pattern.clone(),
                rewrite: r.rewrite.clone(),
                lang: Lang::Python,
                ..rule::Rule::default()
            })
            .collect();
        (python, rules)
    } else {
        rules.into_iter().partition(|r| r.lang == Lang::Python)
    };
    // The Ruby engine first meets a template at `verify`, file by file; an
    // inline one has to be valid Ruby before Ruby files are chosen for it.
    let ruby_template_error = replace
        .filter(|t| inline && !t.trim().is_empty())
        .and_then(|t| match prepare::prepare(t) {
            Err(prepare::PrepareError::Unparseable { message }) => {
                Some(format!("the template is not valid Ruby: {message}"))
            }
            Err(e) => Some(e.to_string()),
            Ok(_) => None,
        });
    let ruby_engine = match ruby_template_error {
        Some(e) => Some(Err(e)),
        None if rules.is_empty() && !inline => None,
        None => Some(crate::engine::Engine::new(rules)),
    };
    let python_engine = (!python_rules.is_empty()).then(|| python::Engine::new(python_rules));
    if !inline
        && let Some(e) = ruby_engine
            .as_ref()
            .and_then(|e| e.as_ref().err())
            .or_else(|| python_engine.as_ref().and_then(|e| e.as_ref().err()))
    {
        eprintln!("rwr: {e}");
        return Exit::PatternError.into();
    }

    // Also whether the tree holds each language's files before `--diff` narrows
    // it: a language the diff did not touch had nothing to search.
    let (walked_ruby, walked_templates, walked_python, (any_ruby, any_python)) =
        profile::span_noted(
            "walk",
            || {
                let walked = source::walk_all(&scoped, common.include_vendored);
                let any = (
                    !walked.ruby.is_empty() || !walked.templates.is_empty(),
                    !walked.python.is_empty(),
                );
                (
                    only_changed(walked.ruby, changed.as_ref()),
                    only_changed(walked.templates, changed.as_ref()),
                    only_changed(walked.python, changed.as_ref()),
                    any,
                )
            },
            |(f, t, p, _)| {
                format!(
                    "{} files, {} template(s), {} Python file(s)",
                    f.len(),
                    t.len(),
                    p.len()
                )
            },
        );

    // Which languages run. With no files at all, Ruby stands in, so an empty
    // scope gives the error it always did (D133).
    let has_ruby = !walked_ruby.is_empty() || !walked_templates.is_empty();
    let has_python = python_in_scope && !walked_python.is_empty();
    let present_ruby = has_ruby || !has_python;
    let ruby_error = ruby_engine.as_ref().and_then(|e| e.as_ref().err()).cloned();
    // For an inline run, whether Python's failure is a template rwr declines
    // for a pattern it can match; a rule file's errors stopped the run above.
    let (python_error, python_declines) =
        match python_engine.as_ref().and_then(|e| e.as_ref().err()) {
            Some(e) if inline => {
                let (why, declines) =
                    python_inline_problem(rule_arg, replace.unwrap_or_default(), e);
                (Some(why), declines)
            }
            Some(e) => (Some(e.clone()), false),
            None => (None, false),
        };
    let run_ruby = ruby_engine.as_ref().is_some_and(Result::is_ok) && present_ruby;
    let run_python = python_engine.as_ref().is_some_and(Result::is_ok) && has_python;
    let mut not_searched: Vec<NotSearched> = Vec::new();
    // Python sites the pattern matches and the template cannot be written to:
    // each file holding one is refused, as a declined file is.
    let mut declined_python: Vec<Refused> = Vec::new();
    // What that search could not read, reported with the rest.
    let mut declined_unread: (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    if inline {
        let failed = [
            (Lang::Ruby, present_ruby, ruby_error),
            (Lang::Python, has_python, python_error),
        ];
        // Runnable nowhere it applies: the argument is what needs fixing, as
        // for a rule file refused at load.
        if !run_ruby && !run_python {
            let mut said: Vec<&str> = Vec::new();
            for (_, present, error) in &failed {
                // Both languages often refuse the same argument the same way.
                if let (true, Some(e)) = (present, error)
                    && !said.contains(&e.as_str())
                {
                    eprintln!("rwr: {e}");
                    said.push(e);
                }
            }
            return Exit::PatternError.into();
        }
        for (lang, present, error) in failed {
            let (true, Some(e)) = (present, error) else {
                continue;
            };
            if lang == Lang::Python && python_declines {
                // Declining the template is only a refusal where there was a
                // site to decline, so the pattern is searched for them.
                let pattern = match python::Pattern::prepare(rule_arg) {
                    Ok(p) => p,
                    Err(why) => {
                        eprintln!("rwr: {why}");
                        return Exit::Error.into();
                    }
                };
                let scan = scan_python(&pattern, &walked_python, changed.as_ref());
                declined_unread = (scan.unparsed, scan.unreadable);
                let mut seen = std::collections::HashSet::new();
                for site in scan.found {
                    if seen.insert(site.file.clone()) {
                        declined_python.push(Refused {
                            line: Some(site.line),
                            reason: format!("line {}:{}: {e}", site.line, site.col),
                            file: site.file,
                        });
                    }
                }
                continue;
            }
            not_searched.push(NotSearched {
                lang: lang.as_str(),
                files: match lang {
                    Lang::Ruby => walked_ruby.len() + walked_templates.len(),
                    Lang::Python => walked_python.len(),
                },
                reason: e,
            });
        }
    }
    // A method designator names a Ruby method: say how many Python files its
    // rule set did not read, rather than letting them look searched.
    if let Some(designator) = designator.as_ref().filter(|_| has_python) {
        not_searched.push(NotSearched {
            lang: "python",
            files: walked_python.len(),
            reason: if mode == Mode::Find {
                let suggestion = format!("$X.{}", designator.name);
                if python::Pattern::prepare(&suggestion).is_ok() {
                    format!(
                        "a method designator names a Ruby method -- for a Python attribute, \
                         search a Python expression such as `{suggestion}`"
                    )
                } else {
                    format!(
                        "a method designator names a Ruby method, and `{}` is not a Python name \
                         -- search a Python expression instead",
                        designator.name
                    )
                }
            } else {
                "a method designator names a Ruby method, and Python renames are not supported \
                 yet"
                .to_string()
            },
        });
    }
    // A rule file holds one language, so a set can lack a language whose files
    // are here. Said rather than left looking searched: a Ruby pack pointed at
    // a Python tree otherwise reads exactly like a clean one.
    if !inline && designator.is_none() {
        if has_python && python_engine.is_none() {
            not_searched.push(NotSearched {
                lang: "python",
                files: walked_python.len(),
                reason: "no Python rule ran -- a rule is Ruby unless its file says `lang: python`"
                    .to_string(),
            });
        }
        if has_ruby && ruby_engine.is_none() {
            not_searched.push(NotSearched {
                lang: "ruby",
                files: walked_ruby.len() + walked_templates.len(),
                reason: "no Ruby rule ran".to_string(),
            });
        }
    }
    // Files were here and no language searched them. Reported in full below,
    // then refused as a pattern error, as D133 has it: searching nothing in
    // scope is not a clean run. Except where a language with a ready engine
    // was left out by `--diff` alone: it had nothing to search, as a diff with
    // no changes at all has nothing.
    let diff_missed = changed.is_some()
        && ((ruby_engine.as_ref().is_some_and(Result::is_ok) && any_ruby && !has_ruby)
            || (python_engine.as_ref().is_some_and(Result::is_ok)
                && python_in_scope
                && any_python
                && !has_python));
    let searched_nothing = !run_ruby && !run_python && (has_ruby || has_python) && !diff_missed;

    let engine = match ruby_engine.filter(|_| run_ruby) {
        Some(Ok(e)) => e,
        // Ruby does not run: an empty set, over no files.
        _ => match crate::engine::Engine::new(Vec::new()) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("rwr: {e}");
                return Exit::Error.into();
            }
        },
    };
    let python_engine = python_engine.and_then(Result::ok).filter(|_| run_python);
    let (files, templates) = if run_ruby {
        (walked_ruby, walked_templates)
    } else {
        (Vec::new(), Vec::new())
    };
    let python_files = if python_engine.is_some() {
        walked_python
    } else {
        Vec::new()
    };
    let rules = engine.rules();

    // Read once and shared between the hierarchy and the scan. Each phase
    // reading independently doubled the I/O, which profiling showed was most of
    // the run -- the files are the cost, not the parsing.
    let reading = profile::now();
    let sources: Vec<source::Source> = files.par_iter().map(|p| source::open(p)).collect();
    profile::mark("read", reading, || {
        let bytes: usize = sources.iter().map(|s| s.bytes().len()).sum();
        format!(
            "{} files, {:.1} MB",
            sources.len(),
            bytes as f64 / 1_048_576.0
        )
    });

    let context = engine.context(&sources);

    /// One source's result, with the label the report prints for it.
    struct Outcome {
        file: String,
        scanned: crate::engine::Scanned,
        refusal: Option<crate::engine::Refusal>,
    }

    let skipped = std::sync::atomic::AtomicUsize::new(0);
    let unparsed: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    // Apart from Ruby's, so text output names the language that did not parse.
    let python_unparsed: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let unreadable: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let scanning = profile::now();
    let outcomes: Vec<Outcome> = files
        .par_iter()
        .zip(&sources)
        .filter_map(|(path, mapped)| {
            // Before the prefilter, which would otherwise decline the empty
            // bytes an unopenable file yields and count it as a file with
            // nothing in it.
            if mapped.unreadable() {
                note(&unreadable, path);
                return None;
            }
            let mapped = mapped.bytes();
            if !engine.may_contribute(mapped) && !engine.may_name_a_rule(mapped) {
                skipped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return None;
            }
            // Materialised only now, for the few files that survive.
            let file = path.display().to_string();
            // git reports paths from the repository root; the walk may have
            // produced relative ones. Resolved only under `--diff`, since it is
            // a syscall and there are eleven thousand files.
            let absolute = changed
                .as_ref()
                .map(|_| path.canonicalize().unwrap_or_else(|_| path.clone()));
            let only = changed
                .as_ref()
                .zip(absolute.as_ref())
                .map(|(changed, absolute)| crate::engine::Only { changed, absolute });

            match engine.scan(&file, mapped, &context, only, common.explain) {
                // A file rwr could not read is a blind spot, and blind spots are
                // reported unconditionally. Templates already had
                // `templates_skipped`; Ruby that does not parse had nothing at
                // all, so a generator template with a `.rb` extension -- or any
                // broken file -- vanished with the run still exiting 0.
                crate::engine::ScanOutcome::Unparseable => {
                    unparsed.lock().map(|mut v| v.push(file)).ok();
                    None
                }
                crate::engine::ScanOutcome::Quiet => None,
                crate::engine::ScanOutcome::Refused(reason) => Some(Outcome {
                    file,
                    scanned: crate::engine::Scanned::default(),
                    refusal: Some(reason),
                }),
                crate::engine::ScanOutcome::Scanned(scanned) => Some(Outcome {
                    file,
                    scanned: *scanned,
                    refusal: None,
                }),
            }
        })
        .collect();
    profile::mark("scan", scanning, || {
        format!("{} files changed", outcomes.len())
    });

    // The `--diff` scope, under a name the report list below does not shadow.
    let scope: Option<&crate::diff::Changed> = changed.as_ref();
    // Templates *can* be parsed, where their tags stitch into a valid program
    // (95% of them do). Those get the same structural treatment as Ruby, and
    // only the rest fall back to the text search below.
    let template_outcomes: Vec<TemplateOutcome> = templates
        .par_iter()
        .filter_map(|path| {
            if !crate::erb::is_erb(path) {
                return None;
            }
            let source = source::open(path);
            let mut current = source.bytes().to_vec();
            let mut sites = 0usize;
            let mut deferred = 0usize;
            let mut by_rule = vec![0usize; rules.len()];
            let mut flagged: Vec<Finding> = Vec::new();
            let mut reported: Vec<(usize, usize)> = Vec::new();
            // Each site a directive accepted, in the template as written: it was
            // shown to you and kept, so it is not residue either.
            let mut accepted: Vec<(usize, usize)> = Vec::new();
            // Each rewritten node's span in `current`, carried through later
            // edits, as `Engine::scan` keeps it.
            let mut rewrote: Vec<(usize, usize)> = Vec::new();
            let mut parsed_ok = false;
            let mut refusal: Option<crate::engine::Refusal> = None;
            let mut widened: Vec<crate::engine::Widened> = Vec::new();
            let absolute = scope.map(|_| path.canonicalize().unwrap_or_else(|_| path.clone()));
            // Read once, from the template as written; `origin` maps a later
            // rule's view of rewritten text back to it.
            let directives = crate::suppress::in_erb(source.bytes())?;
            let mut origin = rewrite::Origin::default();
            let mut used: std::collections::HashSet<(usize, String)> =
                std::collections::HashSet::new();
            let mut suppressed: Vec<crate::suppress::Suppressed> = Vec::new();
            let mut rejections: Vec<crate::engine::Rejection> = Vec::new();

            // Naive by design: re-translate per rule. There are a few hundred
            // templates and they are small, so the simple version costs nothing
            // worth the complexity of threading a live map through the loop.
            'rules: for (index, (rule, prepared)) in engine.prepared().enumerate() {
                // A tag left open: leave it to the text search.
                let translated = crate::erb::translate(&current)?;
                let ruby = ruby_prism::parse(&translated.ruby);
                if ruby.errors().count() > 0 {
                    // Stitching failed: leave it to the text search, which is
                    // weaker and says so.
                    return None;
                }
                parsed_ok = true;
                if !engine.may_contribute(&translated.ruby) {
                    continue;
                }
                let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
                let p_node = p_parsed.node();
                let Some(p_root) = matcher::pattern_root(&p_node) else {
                    continue;
                };
                let criteria = matcher::Criteria {
                    explain: common.explain,
                    ..engine.criteria(index, &context)
                };
                let (mut hits, declined) =
                    matcher::search_explaining(&p_root, &ruby.node(), prepared, &criteria);
                hits.retain(|hit| !crate::erb::is_wrapper(&hit.node));
                // Half a rename, refused as in `.rb` (D125).
                let split = declined.iter().find_map(|r| {
                    let at = crate::erb::template_offset(&translated, r.start)?;
                    let line = source::line_col(source.bytes(), origin.map(at, false)).0;
                    let in_scope = match (scope, absolute.as_deref()) {
                        (Some(changed), Some(absolute)) => changed.touches(absolute, line, line),
                        _ => true,
                    };
                    (r.verdict.splits_a_rename() && in_scope).then_some((line, &r.verdict))
                });
                if let Some((line, verdict)) = split {
                    refusal = Some(crate::engine::Refusal {
                        line: Some(line),
                        reason: format!(
                            "line {line}: {}",
                            verdict.detail(context.has_signatures())
                        ),
                    });
                    break 'rules;
                }
                for r in declined {
                    // Every candidate but the wrapper starts inside a tag.
                    let Some(at) = crate::erb::template_offset(&translated, r.start) else {
                        continue;
                    };
                    let (line, col) = source::line_col(source.bytes(), origin.map(at, false));
                    if let (Some(changed), Some(absolute)) = (scope, absolute.as_deref())
                        && !changed.touches(absolute, line, line)
                    {
                        continue;
                    }
                    rejections.push(crate::engine::Rejection {
                        file: path.display().to_string(),
                        line,
                        col,
                        rule: rule.id.clone(),
                        capture: r.verdict.capture(),
                        constraint: r.verdict.constraint(),
                        detail: r.verdict.detail(context.has_signatures()),
                        bound: r.bound.map(|(a, b)| {
                            String::from_utf8_lossy(&translated.ruby[a..b]).into_owned()
                        }),
                    });
                }
                // The scope, then the directives, as in `.rb`: a site the run
                // was never going to report is not accepted, and its directive
                // is not stale either.
                let id = rule.id.as_deref();
                let constants = rule.constant_captures();
                hits.retain(|hit| {
                    // Accepted where it starts, in the template as written.
                    let at = crate::erb::template_offset(
                        &translated,
                        rewrite::effective_range(&hit.node).0,
                    )
                    .map(|at| origin.map(at, false));
                    let covering =
                        at.and_then(|at| crate::suppress::covering(&directives.directives, id, at));
                    if let Some(d) = covering {
                        used.insert((d.index, id.unwrap_or_default().to_string()));
                    }
                    // Scoped as a `.rb` site is (D105, D106), on the template
                    // lines its edit lands on. A span that does not map ends
                    // past every tag: kept, so whatever the run does with it is
                    // heard.
                    let lines = scope.and(absolute.as_deref()).and_then(|_| {
                        crate::engine::accountable_span(
                            hit,
                            &p_root,
                            prepared,
                            rule.rewrite.as_deref(),
                            &translated.ruby,
                            &constants,
                        )
                        .and_then(|(s, e)| translated.place(s, e))
                        .map(|(s, e)| {
                            (
                                source::line_col(source.bytes(), origin.map(s, false)).0,
                                source::line_col(source.bytes(), origin.map(e, true)).0,
                            )
                        })
                    });
                    if let (Some(changed), Some(absolute), Some((first, last))) =
                        (scope, absolute.as_deref(), lines)
                        && !changed.touches(absolute, first, last)
                    {
                        return false;
                    }
                    if let (Some(_), Some(at)) = (covering, at) {
                        let (start, end) = rewrite::effective_range(&hit.node);
                        if let Some((s, e)) = translated.place(start, end) {
                            accepted.push((origin.map(s, false), origin.map(e, true)));
                        }
                        suppressed.push(crate::suppress::Suppressed {
                            file: path.display().to_string(),
                            line: source::line_col(source.bytes(), at).0,
                            rule: rule.id.clone(),
                            source: "directive",
                        });
                        return false;
                    }
                    if let (Some(changed), Some(absolute), Some((first, last))) =
                        (scope, absolute.as_deref(), lines)
                        && rule.rewrite.is_some()
                        && !changed.holds(absolute, first, last)
                    {
                        widened.push(crate::engine::Widened {
                            file: path.display().to_string(),
                            line: first,
                            last,
                        });
                    }
                    true
                });

                // A finding rule reports where a `.rb` finding would, in the
                // template's own coordinates, and leaves the template alone.
                let Some(template) = rule.rewrite.as_deref() else {
                    let comments = source::comment_ranges(&ruby);
                    for hit in &hits {
                        let (start, end) = rewrite::effective_range(&hit.node);
                        let Some((byte_start, byte_end)) = translated.place(start, end) else {
                            refusal = Some(crate::engine::Refusal::whole(
                                "a finding's place in the template could not be found".to_string(),
                            ));
                            break 'rules;
                        };
                        let byte_start = origin.map(byte_start, false);
                        let byte_end = origin.map(byte_end, true);
                        let (line, col) = source::line_col(source.bytes(), byte_start);
                        reported.push((start, end));
                        crate::engine::record(
                            &mut flagged,
                            Finding {
                                file: path.display().to_string(),
                                line,
                                col,
                                byte_start,
                                byte_end,
                                rule: rule.id.clone().unwrap_or_default(),
                                note: rule.description.clone().unwrap_or_default(),
                                text: source::span_text_without(
                                    &translated.ruby,
                                    start,
                                    end,
                                    Some(&comments),
                                ),
                                via: context.via(hit),
                                lang: "ruby",
                            },
                        );
                    }
                    continue;
                };
                if hits.is_empty() {
                    continue;
                }
                let planned = match rewrite::plan(
                    &hits,
                    &p_root,
                    prepared,
                    template,
                    &translated.ruby,
                    &rule.constant_captures(),
                ) {
                    Ok(planned) => planned,
                    Err(r) => {
                        refusal =
                            Some(crate::erb::refusal(&translated, source.bytes(), &origin, r));
                        break;
                    }
                };
                // The `.rb` guard, on the stitched program: it parses, each
                // site is its template, and nothing outside the sites changed.
                let rewritten = rewrite::apply(&translated.ruby, &planned.edits);
                if let Err(r) = rewrite::check(
                    &ruby.node(),
                    &rewritten,
                    &planned,
                    template,
                    &rule.constant_captures(),
                ) {
                    refusal = Some(crate::erb::refusal(&translated, source.bytes(), &origin, r));
                    break;
                }
                // An edit spanning two tags covers template text that is not
                // Ruby; `splice` refuses it rather than writing HTML into an
                // expression.
                let Some(next) = crate::erb::splice(&translated, &current, &planned.edits) else {
                    refusal = Some(crate::engine::Refusal::whole(
                        "an edit spans two ERB tags, so the text between them is not Ruby"
                            .to_string(),
                    ));
                    break;
                };
                // `splice` placed every edit, so each maps.
                let mut placed: Vec<rewrite::Edit> = planned
                    .edits
                    .iter()
                    .filter_map(|e| {
                        let (start, end) = translated.to_template(e.start, e.end)?;
                        Some(rewrite::Edit {
                            start,
                            end,
                            text: e.text.clone(),
                        })
                    })
                    .collect();
                placed.sort_by_key(|e| e.start);
                // What `check` verified is the stitched program, so the
                // template written must read back as it.
                if let Err(at) = crate::erb::reads_back(&next, rewritten.as_bytes()) {
                    // From the written template back through this rule's
                    // edits, then the earlier rules'; else the first edit.
                    let mut this = rewrite::Origin::default();
                    this.push(placed.clone());
                    let at = at
                        .map(|at| this.map(at, false))
                        .or_else(|| placed.first().map(|e| e.start))
                        .map(|at| rewrite::Position::of(source.bytes(), origin.map(at, false)));
                    let why = "the rewritten template does not read back as the Ruby rwr \
                               verified: the rewrite's text changes the ERB tag it lands in";
                    refusal = Some(crate::engine::Refusal {
                        line: at.as_ref().map(|p| p.line),
                        reason: match at {
                            Some(p) => format!("{p}: {why}"),
                            None => why.to_string(),
                        },
                    });
                    break;
                }
                sites += planned.sites;
                deferred += planned.dropped;
                by_rule[index] += planned.sites;
                current = next;
                let matched: Vec<(usize, usize)> = planned
                    .matched
                    .iter()
                    .filter_map(|&(s, e)| translated.place(s, e))
                    .collect();
                rewrote = rewrote
                    .iter()
                    .chain(&matched)
                    .map(|&(s, e)| {
                        (
                            crate::engine::shifted(&placed, s),
                            crate::engine::shifted(&placed, e),
                        )
                    })
                    .collect();
                origin.push(placed);
            }

            // Once, against the template the whole run produced, as `Engine::scan`
            // does: a site a later rule rewrote is accounted for, not residue. A
            // refused template has none, as a refused `.rb` file has none.
            let mut residue: Vec<Residue> = Vec::new();
            if engine.claims_completeness()
                && refusal.is_none()
                && let Some(translated) = crate::erb::translate(&current)
            {
                let ruby = ruby_prism::parse(&translated.ruby);
                for (rule, prepared) in engine.prepared() {
                    let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
                    let p_node = p_parsed.node();
                    let Some(p_root) = matcher::pattern_root(&p_node) else {
                        continue;
                    };
                    let anchors = residue::anchors(&p_root, prepared, &rule.constraints);
                    if anchors.is_empty() {
                        continue;
                    }
                    let mut found = residue::find(&ruby.node(), &anchors, &[], &translated.ruby);
                    // A node a rule rewrote is accounted for; exact span only,
                    // as in `.rb`.
                    found.retain(|o| {
                        translated
                            .place(o.byte_start, o.byte_end)
                            .is_none_or(|span| !rewrote.contains(&span))
                    });
                    found.extend(residue::in_comments(&ruby, &anchors, &translated.ruby));
                    for o in found {
                        // A site a finding showed you is accounted for, as in
                        // `.rb`; only while nothing was rewritten do the
                        // offsets still agree.
                        if sites == 0
                            && reported
                                .iter()
                                .any(|&(s, e)| o.byte_start >= s && o.byte_start < e)
                        {
                            continue;
                        }
                        let Some(at) = crate::erb::template_offset(&translated, o.byte_start)
                        else {
                            continue;
                        };
                        let at = origin.map(at, false);
                        if accepted.iter().any(|&(s, e)| at >= s && at < e) {
                            continue;
                        }
                        let (line, col) = source::line_col(source.bytes(), at);
                        residue.push(Residue {
                            file: path.display().to_string(),
                            line,
                            col,
                            context: o.context,
                            rule: rule.id.clone(),
                            text: source::line_at(source.bytes(), at),
                        });
                    }
                }
                // A rename expands to several rules and each anchors on the
                // same name, so one occurrence is found once per rule.
                residue.sort_by_key(|r| (r.line, r.col));
                residue.dedup_by_key(|r| (r.line, r.col));
            }

            let file = path.display().to_string();
            let mine: Vec<&str> = rules.iter().filter_map(|r| r.id.as_deref()).collect();
            let stale = crate::suppress::stale(&directives.directives, &mine, &used, &file);
            let unknown = crate::suppress::unrecognised(&directives.directives, &mine, &file);
            let malformed: Vec<crate::suppress::Malformed> = directives
                .malformed
                .iter()
                .map(|&(line, why)| crate::suppress::Malformed {
                    file: file.clone(),
                    line,
                    why,
                })
                .collect();

            // Produced whenever the template *parsed*, findings or not: this is
            // also the record of which templates need no text fallback, and a
            // clean template is exactly one with nothing to report.
            let refusal_free = refusal.is_none();
            parsed_ok.then(|| TemplateOutcome {
                file: path.display().to_string(),
                sites,
                by_rule,
                refusal,
                // A refused template keeps its bytes: partial application of a
                // rule set that could not finish is worse than none.
                rewritten: (sites > 0 && refusal_free).then(|| current.clone()),
                deferred: if refusal_free { deferred } else { 0 },
                residue,
                // A refused template reports its refusal, as a `.rb` file does.
                flagged: if refusal_free { flagged } else { Vec::new() },
                // A refused template writes nothing, so nothing widened.
                widened: if refusal_free { widened } else { Vec::new() },
                // A refused template is audited as a refused `.rb` file is:
                // not at all.
                suppressed: if refusal_free { suppressed } else { Vec::new() },
                stale: if refusal_free { stale } else { Vec::new() },
                unknown: if refusal_free { unknown } else { Vec::new() },
                malformed: if refusal_free { malformed } else { Vec::new() },
                rejections: if refusal_free { rejections } else { Vec::new() },
                markers: directives.markers,
            })
        })
        .collect();

    // A rename is one edit spread over a definition and its call sites, so a
    // directive accepting either end leaves the other end calling a method that
    // no longer exists. `rewrite` wrote exactly that and exited 0 while `check`
    // on the same tree exited 1, so a preview-then-apply CI shape reported
    // success on the apply -- the half-applied edit DESIGN.md names ast-grep
    // for, reached through the id `docs/suppressing.md` tells you to write.
    //
    // There is no honest partial answer, so the run refuses whole: a refusal
    // costs a round trip, a partial write costs a revert. Run-level rather than
    // a per-file `ScanOutcome::Refused`, which declines one file and lets the
    // rest through -- the same broken tree with a louder message. Before the
    // write loop, so nothing has been written when it fires.
    //
    // Refused whole, the run still reports: nothing is written, and every file
    // that caused it is in `refused`, so `-j` names them as stderr does.
    let mut refusals: Vec<Refused> = Vec::new();
    for r in &declined_python {
        eprintln!("rwr: refused {}: {}", r.file, r.reason);
    }
    refusals.extend(declined_python);
    let mut blocked = false;
    // The acceptances a refused rename reports as refusals instead.
    let mut accepted_refused = false;
    if engine.renames_a_definition() {
        // The same decision for the other road to a half-applied rename: a
        // per-file refusal. `ScanOutcome::Refused` is exactly the shape the
        // paragraph above rejects, and the collision guard was still returning
        // it -- so a rename onto a name already bound in the definition's file
        // declined that file and wrote every call site anyway (D120).
        // A refused template is the same half: its call sites keep the old name.
        let declined: Vec<(&str, &crate::engine::Refusal)> = outcomes
            .iter()
            .filter_map(|o| Some((o.file.as_str(), o.refusal.as_ref()?)))
            .chain(
                template_outcomes
                    .iter()
                    .filter_map(|o| Some((o.file.as_str(), o.refusal.as_ref()?))),
            )
            .collect();
        let accepted: Vec<&crate::suppress::Suppressed> = outcomes
            .iter()
            .flat_map(|o| o.scanned.suppressed.iter())
            .chain(template_outcomes.iter().flat_map(|o| o.suppressed.iter()))
            .collect();
        if !declined.is_empty() {
            eprintln!(
                "rwr: refused: {} file(s) cannot take this rename. A rename is one edit \
                 across a definition and every call site, so applying it where it fits \
                 would leave the rest calling a method that no longer exists. Nothing was \
                 written.",
                declined.len()
            );
            for (file, reason) in declined.iter().take(RESIDUE_DETAIL_CAP) {
                eprintln!("  {file}: {reason}");
            }
            if declined.len() > RESIDUE_DETAIL_CAP {
                eprintln!("  ... and {} more", declined.len() - RESIDUE_DETAIL_CAP);
            }
            refusals.extend(
                declined
                    .iter()
                    .map(|(file, reason)| Refused::new(file, reason)),
            );
            blocked = true;
        } else if !accepted.is_empty() {
            eprintln!(
                "rwr: refused: {} rwr:ignore directive(s) accept part of a rename. A rename \
                 is one edit across a definition and every call site, so accepting part of it \
                 leaves the rest calling a method that no longer exists. Nothing was written.",
                accepted.len()
            );
            for s in accepted.iter().take(RESIDUE_DETAIL_CAP) {
                match &s.rule {
                    Some(rule) => eprintln!("  {}:{}: {rule}", s.file, s.line),
                    None => eprintln!("  {}:{}", s.file, s.line),
                }
            }
            if accepted.len() > RESIDUE_DETAIL_CAP {
                eprintln!("  ... and {} more", accepted.len() - RESIDUE_DETAIL_CAP);
            }
            eprintln!(
                "rwr: delete the directive to rename every site -- or, if that site means a \
                 different method of the same name, name the class it belongs to instead."
            );
            refusals.extend(accepted.iter().map(|s| Refused {
                file: s.file.clone(),
                line: Some(s.line),
                reason: "an rwr:ignore directive accepts part of a rename".to_string(),
            }));
            blocked = true;
            accepted_refused = true;
        }
    }

    let mut changed: Vec<Changed> = Vec::new();
    for outcome in &outcomes {
        // A blocked run has already named every file it refused.
        if blocked {
            continue;
        }
        if let Some(reason) = &outcome.refusal {
            eprintln!("rwr: refused {}: {reason}", outcome.file);
            refusals.push(Refused::new(&outcome.file, reason));
            continue;
        }
        if write
            && let Some(text) = &outcome.scanned.rewritten
            && let Err(e) = std::fs::write(&outcome.file, text)
        {
            eprintln!("rwr: cannot write {}: {e}", outcome.file);
            return Exit::Error.into();
        }
        // A file that only contributed residue is not a changed file.
        if outcome.scanned.sites == 0 {
            continue;
        }
        changed.push(Changed {
            file: outcome.file.clone(),
            sites: outcome.scanned.sites,
            at: outcome.scanned.rewrites.clone(),
            rules: outcome
                .scanned
                .by_rule
                .iter()
                .enumerate()
                .filter(|(_, n)| **n > 0)
                .filter_map(|(i, n)| {
                    rules[i].id.as_ref().map(|id| RuleHits {
                        rule: id.clone(),
                        sites: *n,
                    })
                })
                .collect(),
        });
    }

    // Templates cannot be parsed, but they can be searched. This is what turns
    // "356 files were not searched" into "here are the three views that mention
    // the name you are renaming" -- the difference between naming a blind spot
    // and doing something about it.
    // A template rwr parsed needs no text search: it has real evidence.
    let parsed_templates: std::collections::HashSet<&str> =
        template_outcomes.iter().map(|o| o.file.as_str()).collect();

    let mut left_over_text: Vec<Residue> = Vec::new();
    if engine.claims_completeness() && !templates.is_empty() {
        let anchors: Vec<(Option<String>, Vec<u8>)> = engine
            .prepared()
            .flat_map(|(rule, prepared)| {
                let parsed = ruby_prism::parse(prepared.source.as_bytes());
                let found = matcher::pattern_root(&parsed.node())
                    .map(|root| residue::anchors(&root, prepared, &rule.constraints))
                    .unwrap_or_default();
                found
                    .into_iter()
                    .map(|a| (rule.id.clone(), a))
                    .collect::<Vec<_>>()
            })
            .collect();
        left_over_text = text_residue(&templates, &anchors, &parsed_templates);
    }
    // Every rule runs over a template it can read, so one it cannot is a blind
    // spot for every rule, residue or not.
    let templates_skipped = templates.len() - parsed_templates.len();
    let text_searched = engine.claims_completeness();

    for outcome in &template_outcomes {
        // A blocked run has already named every template it refused.
        if blocked {
            continue;
        }
        // Same treatment as a `.rb` refusal: named on stderr, and it sets the
        // exit code. A refusal nobody hears is a silently dropped edit.
        if let Some(reason) = &outcome.refusal {
            eprintln!("rwr: refused {}: {reason}", outcome.file);
            refusals.push(Refused::new(&outcome.file, reason));
            continue;
        }
        if write
            && let Some(text) = &outcome.rewritten
            && let Err(e) = std::fs::write(&outcome.file, text)
        {
            eprintln!("rwr: cannot write {}: {e}", outcome.file);
            return Exit::Error.into();
        }
        if outcome.sites > 0 {
            changed.push(Changed {
                file: outcome.file.clone(),
                sites: outcome.sites,
                rules: outcome
                    .by_rule
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| **n > 0)
                    .filter_map(|(i, n)| {
                        rules[i].id.as_ref().map(|id| RuleHits {
                            rule: id.clone(),
                            sites: *n,
                        })
                    })
                    .collect(),
                // The ERB pass drives its own scan and does not carry per-site
                // offsets back through the fragment map yet, so a template's
                // sites are counted and not located. Absent rather than wrong.
                at: Vec::new(),
            });
        }
    }

    // Python: its own engine over its own files, reporting into the same
    // `Outcome`s (D132). Kept apart from `outcomes` because `by_rule` indexes
    // the engine that produced it, and the Ruby rename accounting below reads
    // `outcomes`' indices as Ruby rules.
    let python_outcomes: Vec<Outcome> = match &python_engine {
        None => Vec::new(),
        Some(py) => {
            let scanning = profile::now();
            let found: Vec<Outcome> = python_files
                .par_iter()
                .filter_map(|path| {
                    let Ok(bytes) = std::fs::read(path) else {
                        note(&unreadable, path);
                        return None;
                    };
                    let file = path.display().to_string();
                    let absolute =
                        scope.map(|_| path.canonicalize().unwrap_or_else(|_| path.clone()));
                    let only = scope
                        .zip(absolute.as_ref())
                        .map(|(changed, absolute)| crate::engine::Only { changed, absolute });
                    match py.scan(&file, &bytes, only, common.explain) {
                        crate::engine::ScanOutcome::Unparseable => {
                            note(&python_unparsed, path);
                            None
                        }
                        crate::engine::ScanOutcome::Quiet => None,
                        crate::engine::ScanOutcome::Refused(reason) => Some(Outcome {
                            file,
                            scanned: crate::engine::Scanned::default(),
                            refusal: Some(reason),
                        }),
                        crate::engine::ScanOutcome::Scanned(mut scanned) => {
                            // `-e` keeps to the scope, as the Ruby engine does.
                            if let Some(o) = only {
                                scanned
                                    .rejections
                                    .retain(|r| o.changed.touches(o.absolute, r.line, r.line));
                            }
                            Some(Outcome {
                                file,
                                scanned: *scanned,
                                refusal: None,
                            })
                        }
                    }
                })
                .collect();
            profile::mark("scan python", scanning, || {
                format!("{} of {} files", found.len(), python_files.len())
            });
            found
        }
    };
    let python_rules = python_engine.as_ref().map_or(&[][..], |p| p.rules());
    for outcome in &python_outcomes {
        if let Some(reason) = &outcome.refusal {
            eprintln!("rwr: refused {}: {reason}", outcome.file);
            refusals.push(Refused::new(&outcome.file, reason));
            continue;
        }
        if blocked {
            continue;
        }
        if write
            && let Some(text) = &outcome.scanned.rewritten
            && let Err(e) = std::fs::write(&outcome.file, text)
        {
            eprintln!("rwr: cannot write {}: {e}", outcome.file);
            return Exit::Error.into();
        }
        if outcome.scanned.sites == 0 {
            continue;
        }
        changed.push(Changed {
            file: outcome.file.clone(),
            sites: outcome.scanned.sites,
            at: outcome.scanned.rewrites.clone(),
            rules: outcome
                .scanned
                .by_rule
                .iter()
                .enumerate()
                .filter(|(_, n)| **n > 0)
                .filter_map(|(i, n)| {
                    python_rules[i].id.as_ref().map(|id| RuleHits {
                        rule: id.clone(),
                        sites: *n,
                    })
                })
                .collect(),
        });
    }
    // Nothing is left uncomputed for Python here: its rules move no name, so
    // residue does not apply (D7), and its directives are read (D134).
    let not_computed: &[NotComputed] = &[];
    let searched_python = run_python || (inline && python_declines && has_python);
    let languages: Vec<&'static str> = [(Lang::Ruby, run_ruby), (Lang::Python, searched_python)]
        .iter()
        .filter(|(_, ran)| *ran)
        .map(|(l, _)| l.as_str())
        .collect();
    // Every account below reads both languages' outcomes.
    let every = || outcomes.iter().chain(&python_outcomes);

    let mut unparsed = unparsed.into_inner().unwrap_or_default();
    unparsed.sort();
    let mut python_unparsed = python_unparsed.into_inner().unwrap_or_default();
    python_unparsed.extend(declined_unread.0);
    python_unparsed.sort();
    let mut unreadable = unreadable.into_inner().unwrap_or_default();
    unreadable.extend(declined_unread.1);
    unreadable.sort();
    // One list in the document, as `find` gives it: each path names its language.
    let every_unparsed: Vec<String> = {
        let mut all: Vec<String> = unparsed.iter().chain(&python_unparsed).cloned().collect();
        all.sort();
        all
    };

    let suppressed: Vec<crate::suppress::Suppressed> = every()
        .flat_map(|o| o.scanned.suppressed.iter().cloned())
        .chain(template_outcomes.iter().flat_map(|o| o.suppressed.clone()))
        .filter(|_| !accepted_refused)
        .collect();
    let stale: Vec<crate::suppress::Stale> = every()
        .flat_map(|o| o.scanned.stale.iter().cloned())
        .chain(template_outcomes.iter().flat_map(|o| o.stale.clone()))
        .collect();
    let unknown: Vec<crate::suppress::Unknown> = every()
        .flat_map(|o| o.scanned.unknown.iter().cloned())
        .chain(template_outcomes.iter().flat_map(|o| o.unknown.clone()))
        .collect();
    let malformed: Vec<crate::suppress::Malformed> = every()
        .flat_map(|o| o.scanned.malformed.iter().cloned())
        .chain(template_outcomes.iter().flat_map(|o| o.malformed.clone()))
        .collect();
    // Over every template the walk found, not only the ones that parsed: a
    // marker outside an ERB comment is as inert in a template rwr read as in
    // one it could not.
    let read: std::collections::HashSet<(&str, usize)> = template_outcomes
        .iter()
        .flat_map(|o| o.markers.iter().map(|at| (o.file.as_str(), *at)))
        .collect();
    let in_templates: Vec<crate::suppress::InTemplate> = template_directives(&templates)
        .into_iter()
        .filter(|d| !read.contains(&(d.file.as_str(), d.at)))
        .collect();

    let mut widened: Vec<crate::engine::Widened> = every()
        .flat_map(|o| o.scanned.widened.iter().cloned())
        .collect();
    widened.extend(
        template_outcomes
            .iter()
            .flat_map(|o| o.widened.iter().cloned()),
    );
    widened.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));

    let mut rejections: Vec<Rejection> = every()
        .flat_map(|o| o.scanned.rejections.iter().cloned())
        .chain(template_outcomes.iter().flat_map(|o| o.rejections.clone()))
        .collect();
    rejections.sort_by(|a, b| (&a.file, a.line, a.col).cmp(&(&b.file, b.line, b.col)));

    let mut findings: Vec<Finding> = every()
        .flat_map(|o| o.scanned.flagged.iter().cloned())
        .chain(
            template_outcomes
                .iter()
                .flat_map(|o| o.flagged.iter().cloned()),
        )
        .collect();
    findings.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    // Rules sharing an id agree on `review:` (checked at load), so the id says.
    let reviews: std::collections::HashMap<&str, &str> = rules
        .iter()
        .chain(python_rules)
        .filter_map(|r| Some((r.id.as_deref()?, r.review.as_deref()?)))
        .collect();
    let flagged: Vec<Flagged> = findings
        .iter()
        .map(|finding| Flagged {
            finding,
            review: reviews.get(finding.rule.as_str()).copied(),
        })
        .collect();

    let mut left_over: Vec<Residue> = every()
        .flat_map(|o| o.scanned.residue.iter().cloned())
        .collect();
    left_over.extend(
        template_outcomes
            .iter()
            .flat_map(|o| o.residue.iter().cloned()),
    );
    left_over.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    changed.sort_by(|a, b| a.file.cmp(&b.file));

    match out {
        Output::Text => {
            for c in &changed {
                let verb = if write { "rewrote" } else { "would rewrite" };
                println!("{}: {verb} {} site(s)", c.file, c.sites);
            }
            if mode == Mode::Find {
                // find's own line format, so a designator run and a pattern run
                // are the same thing to read and to pipe.
                for f in &findings {
                    println!("{}:{}:{}: {}", f.file, f.line, f.col, f.text);
                }
            } else {
                report_findings(&flagged);
            }
            report_by_rule(&changed);
            report_signatures(&findings);
            report_spread(
                &outcomes
                    .iter()
                    .flat_map(|o| o.scanned.spread.iter())
                    .collect::<Vec<_>>(),
                write,
            );
            report_unsafe(&changed, rules.iter().chain(python_rules));
            report_widened(&widened);
            report_rejections(&rejections);
            report_suppressions(&suppressed, &stale, &unknown, &malformed, &in_templates);
            report_unread(&unparsed, &unreadable);
            report_unparsed(&python_unparsed, "Python");
            report_residue(&left_over);
            // Only the templates that fell back: one rwr parsed has real
            // evidence and does not belong in a paragraph about guesses.
            report_text_residue(&left_over_text, templates_skipped, text_searched);
            report_not_searched(&not_searched);
        }
        _ if mode == Mode::Find => {
            // find's document shape, whichever kind of argument produced it: a
            // consumer branches on the verb it ran, not on what it happened to
            // pass.
            let rows: Vec<Found> = findings.iter().map(Found::from).collect();
            let emitted = {
                emit_document(
                    out,
                    &Matches {
                        schema: REPORT_SCHEMA,
                        rwr_version: env!("CARGO_PKG_VERSION"),
                        languages: &languages,
                        matches: &rows,
                        residue: run_ruby.then_some(left_over.as_slice()),
                        not_searched: &not_searched,
                        not_computed,
                        refused: &refusals,
                        audit: Audit {
                            suppressed: &suppressed,
                            stale_suppressions: &stale,
                            unknown_suppressions: &unknown,
                            malformed_directives: &malformed,
                            template_directives: &in_templates,
                        },
                        unseen: Unseen {
                            template_residue: &left_over_text,
                            templates_skipped,
                            unparsed: &every_unparsed,
                            unreadable: &unreadable,
                            opt_in_skipped: &opt_in_skipped,
                            held_back: held.len(),
                        },
                        interpreted: designator,
                    },
                )
            };
            if emitted.is_some() {
                return Exit::Error.into();
            }
        }
        _ => {
            // Residue is the product, not a diagnostic, so it cannot be text-only:
            // an agent runs `-j` and was getting the edits with no account of what
            // they missed at all (D7, principle 3).
            let report = Report {
                schema: REPORT_SCHEMA,
                rwr_version: env!("CARGO_PKG_VERSION"),
                changed: &changed,
                findings: &flagged,
                residue: engine.claims_completeness().then_some(left_over.as_slice()),
                rejections: common.explain.then_some(rejections.as_slice()),
                languages: &languages,
                not_searched: &not_searched,
                not_computed,
                refused: &refusals,
                wrote_beyond_scope: &widened,
                audit: Audit {
                    suppressed: &suppressed,
                    stale_suppressions: &stale,
                    unknown_suppressions: &unknown,
                    malformed_directives: &malformed,
                    template_directives: &in_templates,
                },
                unseen: Unseen {
                    template_residue: &left_over_text,
                    // The templates that got *no* structural read, matching
                    // what the text report says. Counting every template here
                    // claimed a blind spot over files rwr had in fact parsed --
                    // and claimed it in the plane where an agent acts.
                    templates_skipped,
                    unparsed: &every_unparsed,
                    unreadable: &unreadable,
                    opt_in_skipped: &opt_in_skipped,
                    held_back: held.len(),
                },
            };
            if emit_document(out, &report).is_some() {
                return Exit::Error.into();
            }
        }
    }

    // A rename that moved call sites and no definition has applied half of one
    // edit, and until now said so only as residue -- at exit 0, so a script saw
    // success. Worse where the definition sits outside the walked scope, which
    // produces no residue at all and was therefore silent.
    //
    // Not D110's refusal, though it is D110's defect. D110 refuses because the
    // input is jointly unsatisfiable and rwr can see both ends: it found the
    // site, could rewrite it, and was told not to, so deleting the directive is
    // a real round trip. Here rwr did not find the other end, which is a blind
    // spot -- and ~9% of rails methods (3,304 `attr_*`, plus `define_method`,
    // `delegate`, ERB) have no `def` for the definition rule to reach. Refusing
    // those would veto the rename permanently rather than cost a round trip,
    // and would assert a definition does not exist on the strength of not
    // having seen it. So: write, report, and set the exit code (D122).
    //
    // Grouped by rule id, because a designator expands to several rules sharing
    // one -- the definition, the calls, the dispatchers. Asking per run instead
    // would let one group's call rule vouch for another group's definition.
    let mut half_applied: Vec<&str> = Vec::new();
    if engine.renames_a_definition() && !blocked {
        let mut sites: std::collections::HashMap<&str, (usize, usize)> =
            std::collections::HashMap::new();
        for (index, rule) in rules.iter().enumerate() {
            // Only a group that has a definition to move can leave one behind.
            if engine.moves_definition(index)
                && let Some(id) = rule.id.as_deref()
            {
                sites.entry(id).or_default();
            }
        }
        for outcome in &outcomes {
            for (index, hits) in outcome.scanned.by_rule.iter().enumerate() {
                let Some(id) = rules.get(index).and_then(|r| r.id.as_deref()) else {
                    continue;
                };
                if let Some(entry) = sites.get_mut(id) {
                    entry.0 += hits;
                    if engine.moves_definition(index) {
                        entry.1 += hits;
                    }
                }
            }
        }
        half_applied = sites
            .into_iter()
            .filter(|(_, (total, definitions))| *total > 0 && *definitions == 0)
            .map(|(id, _)| id)
            .collect();
        half_applied.sort_unstable();
    }
    if !half_applied.is_empty() {
        for id in &half_applied {
            eprintln!(
                "rwr: {id} moved call site(s) but no definition. A rename is one edit across \
                 a definition and every call site, so this one is half applied -- finish it \
                 by hand, or widen the path if the definition sits outside it."
            );
        }
    }

    profile::report();
    let deferred: usize = every().map(|o| o.scanned.deferred).sum::<usize>()
        + template_outcomes.iter().map(|o| o.deferred).sum::<usize>();
    if deferred > 0 && !blocked {
        eprintln!(
            "rwr: {deferred} further match(es) sat inside a rewritten range; rerun to apply them"
        );
    }

    if searched_nothing {
        eprintln!("rwr: nothing in scope was searched");
        return Exit::PatternError.into();
    }
    if !refusals.is_empty() {
        return Exit::Refused.into();
    }
    if deferred > 0 && write {
        return Exit::Retryable.into();
    }
    // `find` is observation polarity: found is success. Residue does not make it
    // a success -- an occurrence rwr could not tie to this method is precisely
    // not a site of it, and exiting 0 on one would answer "found" to a method
    // that is not there.
    if mode == Mode::Find {
        return if findings.is_empty() {
            Exit::Negative.into()
        } else {
            Exit::Ok.into()
        };
    }
    // `check` is enforcement polarity: nothing to change is success, and
    // something to change is the signal a hook or CI acts on (D22). `rewrite`
    // succeeds either way, having done whatever there was to do.
    // A finding is work to do, exactly as an edit is: `check` exists to fail a
    // gate on it, and a lint that exits 0 gates nothing.
    //
    // A half-applied rename is work to do in the same sense, and it is the one
    // thing `rewrite` returns `Negative` for: the edit it made is real, but the
    // rename is not finished and a script must not read 0 (D122). Not 4, which
    // promises a rerun makes progress; not 5, which promises nothing was
    // written and is what D120 relies on.
    if !half_applied.is_empty() {
        return Exit::Negative.into();
    }
    // A review finding is a question, not work to do: it never fails `check`.
    let gating = flagged.iter().any(|f| f.review.is_none());
    if write || (changed.is_empty() && !gating) {
        Exit::Ok.into()
    } else {
        Exit::Negative.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Agents branch on the exit code before parsing any output, so these
    /// numbers are as much a public contract as the JSON field names.
    #[test]
    fn exit_codes_are_stable() {
        assert_eq!(Exit::Ok.code(), 0);
        assert_eq!(Exit::Negative.code(), 1);
        assert_eq!(Exit::Error.code(), 2);
        assert_eq!(Exit::PatternError.code(), 3);
        assert_eq!(Exit::Retryable.code(), 4);
        assert_eq!(Exit::Refused.code(), 5);
    }

    /// `2` is near-universally "something went wrong" (grep, rg, ruff, rubocop,
    /// biome, jq, semgrep). Handing it any other meaning misleads every agent
    /// that has learned one of those tools.
    #[test]
    fn two_means_error() {
        assert_eq!(Exit::Error.code(), 2);
    }

    /// Retryable and Refused must stay distinguishable: collapsed, an agent
    /// either abandons recoverable work or spins on unrecoverable work.
    #[test]
    fn retryable_is_distinct_from_refused() {
        assert_ne!(Exit::Retryable.code(), Exit::Refused.code());
    }

    #[test]
    fn ndjson_wins_over_json() {
        let c = Common {
            json: true,
            ndjson: true,
            path: vec![],
            include_vendored: false,
            diff: false,
            since: None,
            explain: false,
            ruby: None,
            unsafe_rules: false,
            profile: false,
        };
        assert_eq!(c.output(), Output::Ndjson);
    }
}

/// One fixture's verdict.
///
/// `kind` is a closed vocabulary so a caller can branch without parsing prose.
#[derive(Debug, Serialize)]
struct CaseResult {
    /// The rule declaring the case, and the case's place among its `tests:`.
    rule: String,
    case: usize,
    outcome: &'static str,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actual: Option<String>,
    /// Other rules whose edits are in a failing `actual` (D130).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rewritten_by: Vec<String>,
}

#[derive(Debug, Serialize)]
struct TestReport<'a> {
    schema: u32,
    rwr_version: &'static str,
    cases: &'a [CaseResult],
    /// Rules in the set that declare no fixtures. Named rather than counted --
    /// a pack whose rules are untested must not read like a pack that passed.
    untested: &'a [String],
    passed: usize,
    failed: usize,
    /// Why the run stopped before any case ran. Absent when it ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

/// A `rwr test` run that stopped before any case ran: said on stderr, and
/// under `-j`/`-J` in a document too, since a consumer reads stdout.
fn test_stopped(out: Output, message: &str, exit: Exit) -> ExitCode {
    eprintln!("rwr: {message}");
    if out != Output::Text {
        let report = TestReport {
            schema: 1,
            rwr_version: env!("CARGO_PKG_VERSION"),
            cases: &[],
            untested: &[],
            passed: 0,
            failed: 0,
            error: Some(message),
        };
        if let Some(code) = emit_document(out, &report) {
            return code;
        }
    }
    exit.into()
}

/// Run a rule set's fixtures.
///
/// Two policy differences from `check`, both deliberate. Gating does not apply:
/// `unsafe:` holdback and `ruby:` version checks are application-time policy
/// about *whether* to run a rule, and a fixture tests what it does. And an
/// unparseable snippet is a failing case rather than a skip -- in `check`,
/// skipping a file that does not parse is the contract; here the same behaviour
/// would make a typo'd snippet pass every negative assertion vacuously, which is
/// the commonest fixture bug there is.
fn cmd_test(rule_arg: &str, out: Output) -> ExitCode {
    let rules = match rule::load_all(rule_arg, None) {
        Ok(r) => r,
        Err(e) => return test_stopped(out, &e.to_string(), Exit::PatternError),
    };
    // By id, not by rule: a case runs the whole document's set (D69) and an id
    // is the file's path within the pack, so a list file whose fixtures sit on
    // its first rule has covered every rule in it.
    let tested: std::collections::HashSet<&str> = rules
        .iter()
        .filter(|r| !r.tests.is_empty())
        .filter_map(|r| r.id.as_deref())
        .collect();
    let mut untested: Vec<String> = rules
        .iter()
        .filter(|r| r.tests.is_empty())
        .map(|r| r.id.clone().unwrap_or_else(|| "(unnamed)".to_string()))
        .filter(|id| !tested.contains(id.as_str()))
        .collect();
    untested.sort();
    untested.dedup();
    let cases = match rule::cases(&rules) {
        Ok(c) => c,
        Err(e) => return test_stopped(out, &format!("{rule_arg}: {e}"), Exit::PatternError),
    };

    // The names before the set moves into the engine.
    // `residue:` only means something for a rule set that moves a name (D7).
    // Asserting it on one that does not would pass at zero forever, which is a
    // fixture that looks like coverage and is not.
    let wants_residue = cases.iter().any(|c| c.residue.is_some());

    let names = case_rule_names(&rules);
    let patterns: Vec<String> = rules.iter().map(|r| r.pattern.clone()).collect();
    // Each case's declaring rule and its place in that rule's `tests:`, in the
    // order `rule::cases` returns them.
    let owners: Vec<(usize, usize)> = rules
        .iter()
        .enumerate()
        .flat_map(|(i, r)| (1..=r.tests.len()).map(move |n| (i, n)))
        .collect();
    // Each case runs through its own language's engine, over that language's
    // rules -- a file holds one language, so that is the case's whole set.
    let langs: Vec<Lang> = rules.iter().map(|r| r.lang).collect();
    let (python_rules, rules): (Vec<rule::Rule>, Vec<rule::Rule>) =
        rules.into_iter().partition(|r| r.lang == Lang::Python);
    // Where each engine's rules sit among all of them.
    let positions =
        |lang: Lang| -> Vec<usize> { (0..langs.len()).filter(|&i| langs[i] == lang).collect() };
    let (ruby_at, python_at) = (positions(Lang::Ruby), positions(Lang::Python));
    let engine = match crate::engine::Engine::new(rules) {
        Ok(e) => e,
        Err(e) => return test_stopped(out, &e, Exit::PatternError),
    };
    let python_engine = match python::Engine::new(python_rules) {
        Ok(e) => e,
        Err(e) => return test_stopped(out, &e, Exit::PatternError),
    };
    // After the engines, whose load errors are the ones to fix first.
    if cases.is_empty() {
        // A green nothing is the failure this command exists to prevent, so it
        // must not be how a fixture-less pack reports.
        return test_stopped(
            out,
            &format!("{rule_arg} declares no fixtures -- add `tests:` to a rule"),
            Exit::Error,
        );
    }
    let python_residue = cases
        .iter()
        .zip(&owners)
        .any(|(c, (owner, _))| c.residue.is_some() && langs[*owner] == Lang::Python);

    if python_residue || (wants_residue && !engine.claims_completeness()) {
        return test_stopped(
            out,
            &format!(
                "{rule_arg}: `residue:` needs a rule that moves a name; this set moves none, so \
                 it has no leftovers to count"
            ),
            Exit::PatternError,
        );
    }

    let mut results: Vec<CaseResult> = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let bytes = case.input.as_bytes();
        // The snippet supplies its own context: a rule needing a class or a
        // signature writes it into the input, rather than being handed one.
        let python = langs[owners[index].0] == Lang::Python;
        let outcome = if python {
            python_engine.scan("fixture.py", bytes, None, false)
        } else {
            let sources = [source::Source::Owned(bytes.to_vec())];
            let context = engine.context(&sources);
            engine.scan("fixture.rb", bytes, &context, None, false)
        };
        // Sites per rule, indexed like `rules` was before the split.
        let by_rule: Vec<usize> = match &outcome {
            crate::engine::ScanOutcome::Scanned(s) => {
                let at = if python { &python_at } else { &ruby_at };
                let mut all = vec![0; langs.len()];
                for (i, n) in s.by_rule.iter().enumerate() {
                    all[at[i]] = *n;
                }
                all
            }
            _ => Vec::new(),
        };

        let residue_count = match &outcome {
            crate::engine::ScanOutcome::Scanned(s) => s.residue.len(),
            _ => 0,
        };
        let (kind, actual, findings) = match &outcome {
            crate::engine::ScanOutcome::Unparseable => (
                if python {
                    "invalid_python"
                } else {
                    "invalid_ruby"
                },
                None,
                0,
            ),
            crate::engine::ScanOutcome::Refused(r) => ("refused", Some(r.reason.clone()), 0),
            crate::engine::ScanOutcome::Quiet => ("no_match", None, 0),
            crate::engine::ScanOutcome::Scanned(s) => (
                if s.sites > 0 { "rewrote" } else { "reported" },
                s.rewritten.clone(),
                s.flagged.len(),
            ),
        };
        let text = actual.clone().unwrap_or_else(|| case.input.clone());

        // Every assertion the case makes, not the first one it makes. As an
        // `else if` chain, a case carrying both `output:` and `residue:` checked
        // only `output:` -- a fixture that looks like it asserts two things and
        // asserts one, which is the exact failure the load-time validation
        // exists to prevent, reintroduced at evaluation time.
        let mut failure: Option<(&'static str, Option<String>, Option<String>)> = None;
        let mut passed_as = "no_match";

        if matches!(kind, "invalid_ruby" | "invalid_python") {
            failure = Some((kind, None, None));
        } else if kind == "refused" {
            failure = Some(("refused", None, actual.clone()));
        } else {
            if let Some(want) = &case.output {
                if &text == want {
                    passed_as = "rewrote";
                } else {
                    failure = Some(("output_mismatch", Some(want.clone()), Some(text.clone())));
                }
            }
            if failure.is_none() && case.unchanged == Some(true) {
                if text == case.input {
                    passed_as = "unchanged";
                } else {
                    failure = Some((
                        "unexpected_rewrite",
                        Some(case.input.clone()),
                        Some(text.clone()),
                    ));
                }
            }
            if failure.is_none()
                && let Some(want) = case.residue
            {
                if residue_count == want {
                    passed_as = "accounted";
                } else {
                    failure = Some((
                        "wrong_residue",
                        Some(want.to_string()),
                        Some(residue_count.to_string()),
                    ));
                }
            }
            if failure.is_none()
                && let Some(want) = case.finds
            {
                if findings == want {
                    passed_as = "reported";
                } else {
                    failure = Some((
                        "wrong_finds",
                        Some(want.to_string()),
                        Some(findings.to_string()),
                    ));
                }
            }
        }

        let (outcome_word, kind, expected, actual) = match failure {
            Some((kind, expected, actual)) => ("fail", kind, expected, actual),
            None => ("pass", passed_as, None, None),
        };

        // The whole set runs (D69), so an earlier, wider rule can make a later
        // rule's fixture fail; without naming it the diff reads as an rwr bug.
        let (owner, number) = owners[index];
        let rewritten_by = match &outcome {
            crate::engine::ScanOutcome::Scanned(_)
                if matches!(kind, "output_mismatch" | "unexpected_rewrite") =>
            {
                by_rule
                    .iter()
                    .enumerate()
                    .filter(|&(i, &sites)| sites > 0 && i != owner)
                    .map(|(i, _)| names[i].clone())
                    .collect()
            }
            _ => Vec::new(),
        };

        results.push(CaseResult {
            rule: names[owner].clone(),
            case: number,
            outcome: outcome_word,
            kind,
            expected,
            actual,
            rewritten_by,
        });
    }

    let failed = results.iter().filter(|r| r.outcome == "fail").count();
    let passed = results.len() - failed;

    match out {
        Output::Text => {
            for r in results.iter().filter(|r| r.outcome == "fail") {
                println!("FAIL {} case {} — {}", r.rule, r.case, explain_kind(r.kind));
                if !r.rewritten_by.is_empty() {
                    let by: Vec<String> = r
                        .rewritten_by
                        .iter()
                        .map(|name| {
                            let i = names.iter().position(|n| n == name).unwrap_or_default();
                            format!("{name} (`{}`)", patterns[i])
                        })
                        .collect();
                    println!(
                        "  rewritten by {}, not by the rule declaring this case -- \
                         `rwr test` runs every rule in the set",
                        by.join(", ")
                    );
                }
                if let (Some(want), Some(got)) = (&r.expected, &r.actual) {
                    for line in diff_lines(want, got) {
                        println!("  {line}");
                    }
                }
            }
            println!(
                "{passed} passed, {failed} failed{}",
                if untested.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; {} rule(s) declare no fixtures: {}",
                        untested.len(),
                        untested.join(", ")
                    )
                }
            );
        }
        _ => {
            let report = TestReport {
                schema: 1,
                rwr_version: env!("CARGO_PKG_VERSION"),
                cases: &results,
                untested: &untested,
                passed,
                failed,
                error: None,
            };
            if let Some(code) = emit_document(out, &report) {
                return code;
            }
        }
    }

    if failed > 0 {
        Exit::Negative.into()
    } else {
        Exit::Ok.into()
    }
}

/// Each rule's name in `rwr test` output: its id, numbered when rules share
/// one, as every rule in a list file takes the file's id (D54).
fn case_rule_names(rules: &[rule::Rule]) -> Vec<String> {
    let ids: Vec<&str> = rules
        .iter()
        .map(|r| r.id.as_deref().unwrap_or("(unnamed)"))
        .collect();
    ids.iter()
        .enumerate()
        .map(|(i, id)| {
            if ids.iter().filter(|o| *o == id).count() == 1 {
                return (*id).to_string();
            }
            let n = ids[..=i].iter().filter(|o| *o == id).count();
            format!("{id} rule {n}")
        })
        .collect()
}

/// One line on what a failure kind means, so the diff is not the only clue.
fn explain_kind(kind: &str) -> &'static str {
    match kind {
        "invalid_ruby" | "invalid_python" => {
            "the snippet does not parse; a fixture that cannot be read cannot test anything"
        }
        "refused" => "the rule refused to edit this snippet",
        "output_mismatch" => "the rewrite did not produce the expected source",
        "unexpected_rewrite" => "expected no change, but the snippet was rewritten",
        "wrong_finds" => "wrong number of findings",
        "wrong_residue" => "wrong number of occurrences left unaccounted for",
        _ => "asserts nothing",
    }
}

/// A minimal line diff, enough to see which line moved.
fn diff_lines(want: &str, got: &str) -> Vec<String> {
    let mut out = vec!["--- expected".to_string(), "+++ actual".to_string()];
    let (w, g): (Vec<&str>, Vec<&str>) = (want.lines().collect(), got.lines().collect());
    for line in &w {
        if !g.contains(line) {
            out.push(format!("-{line}"));
        }
    }
    for line in &g {
        if !w.contains(line) {
            out.push(format!("+{line}"));
        }
    }
    // A trailing-newline difference is invisible line by line, and is the
    // commonest YAML slip (`|` versus `|-`).
    if want.ends_with('\n') != got.ends_with('\n') {
        out.push(format!(
            "(expected {} trailing newline, actual {})",
            if want.ends_with('\n') { "a" } else { "no" },
            if got.ends_with('\n') {
                "has one"
            } else {
                "has none"
            }
        ));
    }
    out
}
