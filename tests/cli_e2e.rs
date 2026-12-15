//! End-to-end tests driving the built binary.
//!
//! Per CLAUDE.md, CLI behavior is verified here rather than by hand-running
//! `rwr` — reproducible, CI-checked, and immune to a stale `target/debug/rwr`.

use std::process::{Command, Output};

fn rwr(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(args)
        .output()
        .expect("binary runs")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A temp directory holding one Ruby file.
fn fixture(source: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("fixture.rb"), source).expect("write fixture");
    dir
}

/// The shorthand really searches: one argument routes to `find` and reports
/// structural matches, not a stub.
#[test]
fn bare_pattern_is_shorthand_for_find() {
    let dir = fixture("def a\n  return nil if x\n  # return nil\n  s = \"return nil\"\nend\n");
    let out = rwr(&["return nil", dir.path().to_str().expect("utf8")]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        text.lines().count(),
        1,
        "comment and string literal are not code: {text}"
    );
}

/// Exit 1 means "no match" and is a clean result, not an error.
#[test]
fn no_match_exits_one() {
    let dir = fixture("def a\n  1\nend\n");
    let out = rwr(&["return nil", dir.path().to_str().expect("utf8")]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
}

/// The reported bug, at the boundary it was reported from. Prism gives a bare
/// receiver a different node kind depending on whether the enclosing scope
/// declares the name, so `widget.status` matched the inherited-reader spelling
/// and missed the parameter and block-variable ones -- reporting exit 1, which
/// is the same answer as "no such code exists". A rename sweep therefore
/// rewrote some sites, skipped others, and claimed to be done (D93).
#[test]
fn a_literal_receiver_matches_however_the_scope_declares_it() {
    let cases = [
        ("an inherited reader", "def check\n  widget.status\nend\n"),
        (
            "a keyword parameter",
            "def check(widget:)\n  widget.status\nend\n",
        ),
        (
            "a positional parameter",
            "def check(widget)\n  widget.status\nend\n",
        ),
        (
            "a block parameter",
            "[1].each do |widget|\n  widget.status\nend\n",
        ),
        ("an assigned local", "widget = Widget.new\nwidget.status\n"),
    ];
    for (what, source) in cases {
        let dir = fixture(source);
        let out = rwr(&["widget.status", dir.path().to_str().expect("utf8")]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{what}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// `it` is a block parameter Ruby writes for you, so it has the same two
/// spellings and the same hazard.
#[test]
fn the_implicit_block_parameter_is_a_receiver_like_any_other() {
    let dir = fixture("[1].each do\n  it.status\nend\n");
    let out = rwr(&["it.status", dir.path().to_str().expect("utf8")]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// An argument names an object the same way a receiver does, so the
/// equivalence has to reach there too -- it is "below the root", not
/// "receiver".
#[test]
fn a_literal_argument_matches_a_declared_local_too() {
    let dir = fixture("def a(widget)\n  process(widget)\nend\n");
    let out = rwr(&["process(widget)", dir.path().to_str().expect("utf8")]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The half of the bug that costs the most: the sweep has to actually write
/// the sites it now sees, and write only the method name.
#[test]
fn a_rename_reaches_a_declared_receiver_on_disk() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = "def check(widget:)\n  widget.status == :active\nend\n";
    let file = dir.path().join("fixture.rb");
    std::fs::write(&file, source).expect("write fixture");
    let rule = dir.path().join("rename.yml");
    std::fs::write(&rule, "match: widget.status\nrewrite: widget.state\n").expect("write rule");

    let out = rwr(&[
        "rewrite",
        rule.to_str().expect("utf8"),
        file.to_str().expect("utf8"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&file).expect("read back"),
        "def check(widget:)\n  widget.state == :active\nend\n"
    );
}

/// Ruby's own method notation, given where a rule is expected. It reports the
/// method's sites and proposes no edit, because it names a method without
/// naming a new name for it.
#[test]
fn method_notation_reports_a_methods_sites() {
    let source = [
        "class Account",
        "  def self.display_name",
        "    'Accounts'",
        "  end",
        "",
        "  def self.label",
        "    display_name",
        "  end",
        "end",
        "",
        "puts Account.display_name",
        "puts Account.send(:display_name)",
        "puts other.display_name",
        "",
    ]
    .join("\n");
    let dir = fixture(&source);
    let out = rwr(&[
        "check",
        "Account.display_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let text = String::from_utf8_lossy(&out.stdout);

    // The definition, the implicit-self call, the explicit call, and the
    // dispatcher -- none of which a literal `Account.display_name` pattern sees.
    for want in [
        "def self.display_name",
        "    display_name",
        "puts Account.display_name",
        "puts Account.send(:display_name)",
    ] {
        assert!(text.contains(want), "missing {want}: {text}");
    }
    // A receiver that does not resolve is the blind spot, and is reported as
    // one rather than as a match. On stderr, which is where the account of what
    // a run could not see goes, so stdout stays pipeable.
    let account = stderr(&out);
    assert!(account.contains("could not account for"), "{account}");
    assert!(account.contains("other.display_name"), "{account}");
}

/// The reported bug's other half. `#` opens a Ruby comment, so this used to
/// parse as the bare constant `Account` and report every mention of it at exit
/// 0 -- a confidently wrong answer to "where is this method".
#[test]
fn find_takes_a_method_designator() {
    let source = [
        "class Account",
        "  def self.display_name",
        "    'Accounts'",
        "  end",
        "",
        "  def self.label",
        "    display_name",
        "  end",
        "end",
        "",
        "puts Account.display_name",
        "puts Account.send(:display_name)",
        "puts other.display_name",
        "",
    ]
    .join("\n");
    let dir = fixture(&source);
    let out = rwr(&[
        "find",
        "Account.display_name",
        dir.path().to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = String::from_utf8_lossy(&out.stdout);

    // The definition, the implicit-self call, the explicit call and the
    // dispatcher -- and not the constant, which is what it used to report.
    assert_eq!(text.lines().filter(|l| !l.is_empty()).count(), 4, "{text}");
    assert!(!text.contains("class Account"), "{text}");
    // The reading taken is said out loud, because `Account.display_name` is
    // also a valid pattern.
    assert!(stderr(&out).contains("class method"), "{}", stderr(&out));
}

/// find and rewrite must agree on which sites a designator names: a preview
/// that covered a different set from the apply would make "check, then rewrite"
/// worthless. They share one pipeline so they cannot disagree -- this pins it.
#[test]
fn find_and_rewrite_agree_on_a_designators_sites() {
    let source = [
        "class Account",
        "  def display_name",
        "    'x'",
        "  end",
        "",
        "  def greet",
        "    display_name",
        "  end",
        "end",
        "",
        "acct = Account.new",
        "puts acct.display_name",
        "puts other.display_name",
        "",
    ]
    .join("\n");

    let found = fixture(&source);
    let out = rwr(&[
        "find",
        "Account#display_name",
        found.path().to_str().expect("utf8"),
    ]);
    let sites = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .count();

    let written = fixture(&source);
    let apply = rwr(&[
        "rewrite",
        "Account#display_name",
        "-r",
        "full_name",
        written.path().to_str().expect("utf8"),
    ]);
    assert_eq!(apply.status.code(), Some(0), "{}", stderr(&apply));
    let after = std::fs::read_to_string(written.path().join("fixture.rb")).expect("read");

    assert_eq!(
        sites,
        after.matches("full_name").count(),
        "find reported {sites} sites, rewrite wrote a different number: {after}"
    );
    // And the one neither of them claims stays put, in both.
    assert!(after.contains("puts other.display_name"), "{after}");
}

/// find's polarity is observation: found is 0, nothing found is 1. Residue does
/// not make it a success -- an occurrence rwr could not tie to this method is
/// precisely not a site of it, so exiting 0 would answer "found" for a method
/// that is not there.
#[test]
fn a_designator_with_only_residue_exits_one() {
    let dir = fixture("class Account\nend\n\nputs other.display_name\n");
    let out = rwr(&[
        "find",
        "Account#display_name",
        dir.path().to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    // Reported all the same: the blind spot is never conditional.
    assert!(
        stderr(&out).contains("could not account for"),
        "{}",
        stderr(&out)
    );
}

/// `find -j` carries the account of what the search could not see. It used to
/// collect residue, print it, and drop it from the document entirely -- so an
/// agent got matches with no blind-spot report at all.
#[test]
fn find_json_carries_residue_and_the_reading() {
    let dir = fixture(
        "class Account\n  def display_name\n    'x'\n  end\nend\n\nputs other.display_name\n",
    );
    let out = rwr(&[
        "find",
        "Account#display_name",
        dir.path().to_str().expect("utf8"),
        "-j",
    ]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid json");
    assert!(!doc["matches"].as_array().expect("matches").is_empty());
    assert!(!doc["residue"].as_array().expect("residue").is_empty());
    assert_eq!(doc["interpreted"]["kind"], "instance");
    assert_eq!(doc["interpreted"]["class"], "Account");
}

/// `col` is a character column, which is what `coordinate_conventions`
/// promises and what an editor, an annotation and a human all assume.
///
/// Two characters wide apart in byte length, because a 2-byte one makes the
/// byte column coincide with the right answer here by accident -- the extra
/// byte cancels the 0-based/1-based gap against `byte_start` -- and a test
/// written on that example passes while the bug is live.
#[test]
fn the_reported_column_counts_characters_not_bytes() {
    for (what, source, col, byte_start) in [
        (
            "a two-byte character",
            "x = \"caf\u{e9}\"; Widget.new\n",
            13,
            13,
        ),
        (
            "a four-byte character",
            "x = \"\u{1f389}\"; Widget.new\n",
            10,
            12,
        ),
    ] {
        let dir = fixture(source);
        let out = rwr(&[
            "find",
            "Widget.new",
            dir.path().to_str().expect("utf8"),
            "-j",
        ]);
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid json");
        let m = &doc["matches"][0];
        assert_eq!(m["col"], col, "{what}: {m}");
        // Pinned alongside so the two can never be silently conflated again.
        assert_eq!(m["byte_start"], byte_start, "{what}: {m}");
    }
}

/// A bare pattern is still a pattern, and adding `()` is how the literal call
/// shape stays reachable now that the two-part spelling names the method.
#[test]
fn a_pattern_is_not_read_as_a_designator() {
    let dir = fixture(
        "class Account\n  def self.display_name\n    'x'\n  end\nend\n\nputs Account.display_name\n",
    );
    let out = rwr(&[
        "find",
        "Account.display_name()",
        dir.path().to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    // Only the literal call, not the definition a designator would also report.
    assert_eq!(text.lines().filter(|l| !l.is_empty()).count(), 1, "{text}");
    assert!(text.contains("puts Account.display_name"), "{text}");
    assert!(!stderr(&out).contains("read `"), "no reading to disclose");
}

/// A designator names a method but not a new name for it, so `rewrite` has
/// nothing to write. It must refuse: the version this replaced reported the
/// method's sites and exited 0 having changed nothing.
#[test]
fn rewriting_a_method_with_no_new_name_refuses() {
    let dir = fixture("class Account\n  def display_name\n    'x'\n  end\nend\n");
    let before = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    let out = rwr(&[
        "rewrite",
        "Account#display_name",
        dir.path().to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(stderr(&out).contains("-r <new_name>"), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read"),
        before,
        "a refusal writes nothing"
    );
}

/// Deleting a *method* is not a rename and rwr will not guess what it would
/// mean. Left alone, `-d` renamed the method to the empty string, which built
/// templates matching nothing -- so it exited 0 having done nothing.
#[test]
fn deleting_a_method_designator_refuses() {
    let dir = fixture("class Account\n  def display_name\n    'x'\n  end\nend\n");
    let before = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    for args in [
        vec!["rewrite", "Account#display_name", "-d"],
        vec!["check", "Account#display_name", "-d"],
        vec!["check", "Account#display_name", "-r", ""],
    ] {
        let mut argv = args.clone();
        argv.push(dir.path().to_str().expect("utf8"));
        let out = rwr(&argv);
        assert_eq!(out.status.code(), Some(5), "{args:?}: {}", stderr(&out));
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read"),
        before
    );
}

/// A rename target that is not a Ruby method name is refused rather than
/// silently matching nothing. This reached rwr through a rule file long before
/// the designator existed: `rename: "not a name!"` reported every site as
/// residue and exited 0, so a typo read as "clean, nothing to do".
#[test]
fn a_rename_to_a_non_method_name_is_refused() {
    let dir = fixture("class Account\n  def display_name\n    'x'\n  end\nend\n");
    std::fs::write(
        dir.path().join("rename.yml"),
        "method: Account#display_name\nrename: \"not a name!\"\n",
    )
    .expect("write rule");
    let out = rwr(&[
        "check",
        dir.path().join("rename.yml").to_str().expect("utf8"),
        dir.path().to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("not a Ruby method name"),
        "{}",
        stderr(&out)
    );
}

/// `-r` through the notation is the whole rename, not a rewrite of the one call
/// shape -- so the definition and the dispatcher move with the call sites.
#[test]
fn a_designator_with_a_new_name_renames_every_spelling() {
    let source = [
        "class Account",
        "  def self.display_name",
        "    'Accounts'",
        "  end",
        "",
        "  def self.label",
        "    display_name",
        "  end",
        "end",
        "",
        "puts Account.display_name",
        "puts Account.send(:display_name)",
        "puts other.display_name",
        "",
    ]
    .join("\n");
    let dir = fixture(&source);
    let out = rwr(&[
        "rewrite",
        "Account.display_name",
        "-r",
        "full_name",
        dir.path().to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    for want in [
        "def self.full_name",
        "    full_name",
        "puts Account.full_name",
        "puts Account.send(:full_name)",
    ] {
        assert!(after.contains(want), "missing {want}: {after}");
    }
    // A receiver that does not resolve is not this method, so it keeps its name
    // and is reported instead.
    assert!(after.contains("puts other.display_name"), "{after}");
    assert!(
        stderr(&out).contains("could not account for"),
        "{}",
        stderr(&out)
    );
}

/// The sites a finding reported are accounted for. Residue means "neither
/// rewritten nor shown to you", and a finding rule rewrites nothing -- so
/// without this every site came back twice, once as a finding and again as an
/// occurrence the run could not account for.
#[test]
fn a_reported_site_is_not_also_reported_as_residue() {
    let dir = fixture("class Account\n  def display_name\n    \"x\"\n  end\nend\n");
    let out = rwr(&[
        "check",
        "Account#display_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("def display_name"), "{text}");
    let account = stderr(&out);
    assert!(
        !account.contains("could not account for"),
        "the definition was reported, so nothing is left over: {account}"
    );
}

/// The reported case. A matcher's own error message names it, and a rename that
/// only touches code leaves that message pointing at a method nobody can call.
/// The prose is reported, never rewritten.
#[test]
fn a_rename_reports_the_name_left_behind_in_prose() {
    let source = [
        "class Matchers",
        "  # Example:",
        "  #   expect(router).to have_fetched(\"accounts\")",
        "  def have_fetched(*subgraphs) = subgraphs",
        "",
        "  def check!(router)",
        "    raise ArgumentError, \"have_fetched reads a Router trace\" unless router",
        "  end",
        "end",
        "",
    ]
    .join("\n");
    let dir = fixture(&source);
    let out = rwr(&[
        "rewrite",
        "Matchers#have_fetched",
        "-r",
        "have_fetched_subgraphs",
        dir.path().to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let account = stderr(&out);
    assert!(account.contains("comment"), "{account}");
    assert!(account.contains("prose"), "{account}");
    assert!(account.contains("Prose:"), "{account}");

    // Prose is reported, not rewritten: rwr cannot tell a reference from an
    // ordinary word, so touching it would be a guess.
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    assert!(after.contains("def have_fetched_subgraphs"), "{after}");
    assert!(
        after.contains("\"have_fetched reads a Router trace\""),
        "{after}"
    );
}

/// A hand-written `def` rename claimed completeness and then had no anchor, so
/// it searched for nothing and reported an empty residue list — which reads as
/// "nothing left over" rather than "nothing was looked for".
#[test]
fn a_def_pattern_rename_still_accounts_for_what_it_missed() {
    let dir = fixture("class A\n  # display_name is the label\n  def display_name = 1\nend\n");
    let out = rwr(&[
        "check",
        "def display_name = $B",
        "-r",
        "def full_name = $B",
        dir.path().to_str().expect("utf8"),
    ]);
    let account = stderr(&out);
    assert!(account.contains("could not account for"), "{account}");
    assert!(account.contains("display_name is the label"), "{account}");
}

/// `$$$A` is another tool's spelling for a run of nodes. Prism's own error names
/// the symptom, not the cause, so the pattern error carries the rwr spelling.
#[test]
fn another_tools_metavariable_spelling_is_named() {
    let out = rwr(&["find", "foo($$$A)"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("*$NAME"), "{}", stderr(&out));
}

/// A pattern that is not valid Ruby gets its own code, distinct from an I/O or
/// internal failure -- the caller must fix the rule, not the invocation.
#[test]
fn unparseable_pattern_exits_three() {
    let out = rwr(&["def foo("]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
}

/// Trailing positionals are paths, rg-style, and must not be mistaken for a
/// replacement -- which is why the replacement is a flag (D31). Scoping to a
/// directory without matches must find nothing.
#[test]
fn trailing_positionals_scope_the_search() {
    let has = fixture("def a\n  return nil\nend\n");
    let hasnt = fixture("def a\n  1\nend\n");

    let hit = rwr(&["return nil", has.path().to_str().expect("utf8")]);
    assert_eq!(hit.status.code(), Some(0), "{}", stderr(&hit));

    let miss = rwr(&["return nil", hasnt.path().to_str().expect("utf8")]);
    assert_eq!(miss.status.code(), Some(1), "{}", stderr(&miss));
}

/// The safety property behind D30, asserted on the filesystem rather than on a
/// message: the shorthand is read-only *by construction*. A pattern plus a
/// replacement previews and must never write, because a terse two-argument
/// command that silently mutated a repo is exactly the foot-gun D29 removed the
/// mode flags to avoid.
#[test]
fn shorthand_with_replacement_cannot_reach_rewrite() {
    let dir = fixture("def a\n  return nil\nend\n");
    let file = dir.path().join("fixture.rb");
    let before = std::fs::read(&file).expect("read");

    let out = rwr(&[
        "return nil",
        "-r",
        "return",
        dir.path().to_str().expect("utf8"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected preview: {}",
        stderr(&out)
    );

    let after = std::fs::read(&file).expect("read");
    assert_eq!(before, after, "the shorthand wrote to disk");
}

/// And the verb does write, so the invariant above is about the shorthand
/// rather than about rwr being unable to rewrite at all.
#[test]
fn the_rewrite_verb_writes() {
    let dir = fixture("def a\n  return nil\nend\n");
    let file = dir.path().join("fixture.rb");

    let out = rwr(&[
        "rewrite",
        "return nil",
        "-r",
        "return",
        dir.path().to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let after = String::from_utf8(std::fs::read(&file).expect("read")).expect("utf8");
    assert_eq!(after, "def a\n  return\nend\n");
}

/// The hierarchy reads every file, and this is the case that proves it must.
///
/// `Widget = Premium` names neither the class the rename is about nor anything
/// structural -- no `class`, no `<`, no mixin keyword. Premium only becomes
/// interesting in the *second* round, by which time a pre-filtered candidate
/// list has already dropped the file that mentions it. There used to be such a
/// filter; it cost two silent under-reports and this third gap, and measured
/// against no filter at all it parsed the same 60 files of 3,321 while taking
/// longer to run.
#[test]
fn the_hierarchy_reaches_a_file_with_no_structural_signal() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        dir.path().join("a.rb"),
        "class Account\n  def display_name; 1; end\nend\n",
    )
    .expect("write");
    std::fs::write(dir.path().join("b.rb"), "class Premium < Account\nend\n").expect("write");
    // Names Premium, not Account, and carries no structural signal.
    std::fs::write(
        dir.path().join("c.rb"),
        "Widget = Premium\nWidget.new.display_name\n",
    )
    .expect("write");
    let rule = dir.path().join("r.yml");
    std::fs::write(&rule, "method: Account#display_name\nrename: full_name\n").expect("write");

    let out = rwr(&[
        "rewrite",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(dir.path().join("c.rb")).expect("read back");
    assert!(
        after.contains("Widget.new.full_name"),
        "alias to a class found in a later round: {after}"
    );
}

/// A rename reaches code written through a constant alias.
///
/// `Alias = Account` is a second name for one class, so `Alias.new.foo` is
/// `Account#foo` and a rename that stops at the spelling leaves a
/// NoMethodError behind. The alias carries no structural signal at all -- no
/// `class`, no `<`, no mixin keyword -- so the file holding it has to be
/// admitted by the class name it mentions.
#[test]
fn a_rename_follows_a_constant_alias() {
    let dir = fixture(
        "class Account\n  def display_name; 1; end\nend\n\nAlias = Account\nAlias.new.display_name\n",
    );
    let rule = dir.path().join("r.yml");
    std::fs::write(&rule, "method: Account#display_name\nrename: full_name\n").expect("write");

    let out = rwr(&[
        "rewrite",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read back");
    assert!(after.contains("Alias.new.full_name"), "alias call: {after}");
    assert!(after.contains("def full_name"), "definition: {after}");
    // The alias itself names a class, not a method, and must not be renamed.
    assert!(
        after.contains("Alias = Account"),
        "the alias survives: {after}"
    );
}

/// A rule that matches inside its own capture must not be refused.
///
/// `$R.freeze` matches `x.freeze.freeze` twice: the outer match captures
/// `x.freeze`, and the inner one rewrites exactly that text. The binding check
/// saw a capture holding different code afterwards and refused a correct
/// rewrite outright -- the failure mode that matters most for a checker, since
/// it breaks work that was fine. A nested site inside the capture's span is now
/// what tells the two cases apart.
#[test]
fn a_rewrite_nested_inside_its_own_capture_is_not_refused() {
    let dir = fixture("a = x.freeze.freeze\n");
    let out = rwr(&[
        "rewrite",
        "$R.freeze",
        "-r",
        "$R.frozen_copy",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read back");
    assert_eq!(
        after, "a = x.frozen_copy.frozen_copy\n",
        "both sites rewrite"
    );
}

/// Sequence transforms, end to end through a rule file.
///
/// The pack shipped exactly one rule using `*$ITEMS.sort` and it was removed --
/// a rewrite that risks behaviour for tidiness does not belong in a pack run
/// unattended. That left a documented capability with unit coverage only, and a
/// feature nothing exercises end to end is one that breaks quietly, so this
/// stands in for the rule that used to.
#[test]
fn a_sequence_transform_reorders_a_captured_run() {
    let dir = fixture("PERMS = [:zebra, :apple]\norder = [:zebra, :apple]\n");
    let rule = dir.path().join("r.yml");
    std::fs::write(
        &rule,
        "match: $C = [*$ITEMS]\nwhere:\n  $C: { is: constant }\nrewrite: $C = [*$ITEMS.sort]\n",
    )
    .expect("write");

    let out = rwr(&[
        "rewrite",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read back");
    // The constant sorts; the local is not a constant and is left exactly alone.
    assert!(after.contains("PERMS = [:apple, :zebra]"), "{after}");
    assert!(after.contains("order = [:zebra, :apple]"), "{after}");
}

/// A transform rwr does not recognise is refused rather than written out.
/// `items.srot` in the source would parse and mean something else -- the silent
/// wrong rewrite the whole refusal contract exists to prevent.
#[test]
fn an_unknown_sequence_transform_is_refused() {
    let dir = fixture("PERMS = [:zebra, :apple]\n");
    let rule = dir.path().join("r.yml");
    std::fs::write(
        &rule,
        "match: $C = [*$ITEMS]\nwhere:\n  $C: { is: constant }\nrewrite: $C = [*$ITEMS.srot]\n",
    )
    .expect("write");

    let out = rwr(&[
        "rewrite",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    let text = format!("{}{}", stderr(&out), String::from_utf8_lossy(&out.stdout));
    assert_ne!(out.status.code(), Some(0), "must not succeed: {text}");
    assert!(text.contains("srot"), "names the suffix: {text}");
    // Readable, not a Debug struct: a refusal is the product, not a diagnostic.
    assert!(
        text.contains("is not a sequence transform"),
        "explains itself: {text}"
    );
    // And nothing was written.
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read back");
    assert_eq!(
        after, "PERMS = [:zebra, :apple]\n",
        "file must be untouched"
    );
}

/// A rule with no `rewrite:` is a lint: it flags a shape for a human without
/// proposing an edit. Some things are worth surfacing and not worth rewriting.
#[test]
fn a_rule_without_a_template_is_a_finding() {
    let dir = fixture("a = Company.where(x: 1).size\n");
    let rule = dir.path().join("r.yml");
    std::fs::write(
        &rule,
        "id: relation-size\ndescription: say which you meant\nmatch: $R.where($C).size\n",
    )
    .expect("write");

    let out = rwr(&[
        "check",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("finding(s), no edit proposed"), "{text}");
    assert!(text.contains("say which you meant"), "{text}");
    // A finding is work to do, exactly as an edit is -- a lint that exits 0
    // gates nothing.
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));

    // And it writes nothing.
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    assert_eq!(after, "a = Company.where(x: 1).size\n");
}

/// A finding's product is the skim, so a site that spans lines has to arrive
/// whole. Reported as its first line, a leading-dot chain is the bare receiver
/// -- `orders` -- which names nothing a reader can act on, while `-j` carried
/// offsets covering both lines all along.
#[test]
fn a_finding_that_spans_lines_is_reported_whole() {
    let dir = fixture("def go\n  orders\n    .each { |o| puts o.customer.name }\nend\n");
    let rule = dir.path().join("r.yml");
    std::fs::write(
        &rule,
        "id: perf/n-plus-one\ndescription: a hop per element\nmatch: $R.each { |$X| $B }\n",
    )
    .expect("write");

    let out = rwr(&[
        "check",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("orders.each { |o| puts o.customer.name }"),
        "{text}"
    );

    let json = rwr(&[
        "check",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    let report: serde_json::Value = serde_json::from_slice(&json.stdout).expect("json");
    let found = &report["findings"][0];
    assert_eq!(
        found["text"], "orders.each { |o| puts o.customer.name }",
        "{report}"
    );
    // The offsets were never the problem; they are what the text now agrees
    // with.
    let (start, end) = (
        found["byte_start"].as_u64().expect("start"),
        found["byte_end"].as_u64().expect("end"),
    );
    let src = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    assert!(
        src[start as usize..end as usize].contains('\n'),
        "the site really does span lines"
    );
}

/// A bare pattern is not a rule file, so it never reaches the lint path.
#[test]
fn a_bare_pattern_without_a_template_still_fails() {
    let dir = fixture("def a\n  return nil\nend\n");
    let out = rwr(&["check", "return nil", dir.path().to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
}

/// A rule argument that is neither a path nor a built-in names what it tried,
/// rather than reporting the *next* problem it would have hit.
#[test]
fn an_unknown_rule_lists_the_built_ins() {
    let err = stderr(&rwr(&["check", "no-such-rule"]));
    assert!(err.contains("no-such-rule"), "{err}");
    assert!(err.contains("style/return-nil"), "{err}");
}

/// The pack is compiled in, so an installed binary can run it from anywhere --
/// there is no `rules/` next to the executable.
#[test]
fn the_built_in_pack_resolves_by_name() {
    let dir = fixture("def a\n  return nil\nend\n");
    let out = rwr(&["check", "style/return-nil", dir.path().to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
}

/// `check` inverts polarity deliberately (D22): a clean tree is success, so a
/// git hook does not block a commit where a rule correctly matches nothing.
#[test]
fn check_exits_zero_when_clean_and_one_when_there_is_work() {
    let clean = fixture("def a\n  1\nend\n");
    let dirty = fixture("def a\n  return nil\nend\n");
    let rule = clean.path().join("r.yml");
    std::fs::write(&rule, "match: return nil\nrewrite: return\n").expect("write rule");

    let out = rwr(&[
        "check",
        rule.to_str().unwrap(),
        clean.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "clean tree is success");

    let out = rwr(&[
        "check",
        rule.to_str().unwrap(),
        dirty.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1), "work to do is the signal");
}

/// `check` never writes, whatever it finds.
#[test]
fn check_never_writes() {
    let dir = fixture("def a\n  return nil\nend\n");
    let file = dir.path().join("fixture.rb");
    let before = std::fs::read(&file).expect("read");
    let rule = dir.path().join("r.yml");
    std::fs::write(&rule, "match: return nil\nrewrite: return\n").expect("write rule");

    rwr(&[
        "check",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(std::fs::read(&file).expect("read"), before);
}

/// The account of what a rule could not see reaches the output, and names the
/// class of each occurrence. Without this the blind-spot report could regress
/// to silence and nothing would notice.
#[test]
fn a_rename_reports_what_it_could_not_account_for() {
    // `delegate` forwards to *another* class, so which method the symbol names
    // cannot be settled from here -- the genuine blind spot.
    //
    // This used to use `attr_reader :display_name`, which is no longer one: a
    // macro whose every symbol lands on the enclosing class is now rewritten.
    // The fixture had quietly become a specification for the limitation rather
    // than a test of the report, which is the failure D85 already recorded once.
    let dir = fixture(
        "class Account\n  delegate :display_name, to: :other\n  def display_name; 1; end\nend\n",
    );
    let rule = dir.path().join("r.yml");
    std::fs::write(&rule, "method: Account#display_name\nrename: full_name\n").expect("write");

    let out = rwr(&[
        "check",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    let err = stderr(&out);
    assert!(err.contains("could not account for"), "{err}");
    assert!(
        err.contains("Symbol"),
        "the attr_reader symbol is a blind spot: {err}"
    );
}

/// The shipped pack loads as a directory and says which rule did what.
///
/// Pins two things at once: `--help` promises a directory of rules, and a pack
/// is useless without attribution -- "27 sites changed" across five rules is
/// not a reviewable answer.
#[test]
fn the_shipped_pack_names_the_rule_that_fired() {
    let dir = fixture(
        "class Widget\n  def go(items)\n    items.select { |i| i.ready? }.first\n  end\n\n  def nothing\n    return nil\n  end\nend\n",
    );
    let pack = concat!(env!("CARGO_MANIFEST_DIR"), "/rules");

    let out = rwr(&[
        "check",
        pack,
        dir.path().to_str().unwrap(),
        "-j",
        "--unsafe",
    ]);
    let text = String::from_utf8_lossy(&out.stdout);
    let report: serde_json::Value = serde_json::from_str(&text).expect("json");
    let rules = &report["changed"][0]["rules"];
    let named: Vec<&str> = rules
        .as_array()
        .expect("rules array")
        .iter()
        .map(|r| r["rule"].as_str().expect("rule id"))
        .collect();
    assert!(named.contains(&"performance/detect"), "{text}");
    assert!(named.contains(&"style/return-nil"), "{text}");
}

/// A site counts once however many edits it takes.
///
/// `select { }.first` -> `detect { }` is a shape change that the structural
/// diff splits into two edits. Reporting edits would say "2 sites" for one
/// place a reader sees in the diff.
#[test]
fn a_site_counts_once_however_many_edits_it_takes() {
    let dir = fixture("items.select { |i| i.ready? }.first\n");
    let rule = dir.path().join("r.yml");
    std::fs::write(
        &rule,
        "match: $R.select { |$P| $B }.first\nrewrite: $R.detect { |$P| $B }\n",
    )
    .expect("write");

    let out = rwr(&[
        "check",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    let text = String::from_utf8_lossy(&out.stdout);
    let report: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(report["changed"][0]["sites"], 1, "{text}");
}

/// A run with no rule left to run still answers `-j`/`-J` with its document,
/// carrying how many rules were held back, rather than printing nothing.
#[test]
fn a_run_with_no_rule_left_still_emits_its_document() {
    let dir = fixture("a = xs.inject(:+)\n");
    let path = dir.path().to_str().expect("utf8");
    for flag in ["-j", "-J"] {
        let out = rwr(&["check", "performance/sum", path, flag]);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("a document");
        assert_eq!(doc["held_back"], 1, "{doc}");
        assert_eq!(doc["changed"], serde_json::json!([]), "{doc}");
    }

    let rule = rule_with(dir.path(), "empty.yml", "[]\n");
    let out = rwr(&["check", rule.to_str().expect("utf8"), path, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("a document");
    assert!(doc.get("held_back").is_none(), "{doc}");
    assert!(stderr(&out).contains("no rules"), "{}", stderr(&out));
}

/// A rule held back for being unsafe must not look like a rule that found
/// nothing: the run always says how many were skipped (D57). The reasons are
/// one flag away rather than on every run -- six lines of stderr per
/// pre-commit is how a report trains people to stop reading it.
#[test]
fn held_back_rules_are_reported_not_silent() {
    let dir = fixture("a = xs.inject(:+)\n");

    let quiet = rwr(&["check", "performance/sum", dir.path().to_str().unwrap()]);
    let err = stderr(&quiet);
    assert!(err.contains("held back"), "{err}");
    assert!(err.contains("--unsafe"), "{err}");
    assert!(!err.contains("empty collection"), "terse by default: {err}");

    let why = rwr(&[
        "check",
        "performance/sum",
        dir.path().to_str().unwrap(),
        "-e",
    ]);
    assert!(
        stderr(&why).contains("empty collection"),
        "the reason is one flag away: {}",
        stderr(&why)
    );
    assert_eq!(
        quiet.status.code(),
        Some(0),
        "nothing ran, so nothing to do"
    );

    let asked = rwr(&[
        "check",
        "performance/sum",
        dir.path().to_str().unwrap(),
        "--unsafe",
    ]);
    assert_eq!(asked.status.code(), Some(1), "{}", stderr(&asked));
    let text = String::from_utf8_lossy(&asked.stdout);
    assert!(
        text.contains("empty collection"),
        "the caveat prints next to the diff: {text}"
    );
}

/// `{foo:}` is a syntax error before Ruby 3.1, and `verify` cannot catch it --
/// Prism parses modern Ruby, so the output is valid there. The guard has to come
/// from the codebase's declared version (Q6).
#[test]
fn a_rule_needing_a_newer_ruby_is_held_back() {
    let dir = fixture("a = { x: x }\n");
    std::fs::write(dir.path().join(".ruby-version"), "2.7.8\n").expect("write");

    let out = rwr(&[
        "check",
        "style/hash-shorthand",
        dir.path().to_str().unwrap(),
    ]);
    let err = stderr(&out);
    assert!(err.contains("newer Ruby"), "{err}");
    assert!(err.contains("2.7"), "says what it found, and where: {err}");
    assert_eq!(out.status.code(), Some(0), "nothing ran, so nothing to do");

    // The same tree on a Ruby that has the syntax.
    std::fs::write(dir.path().join(".ruby-version"), "3.2.2\n").expect("write");
    let ok = rwr(&[
        "check",
        "style/hash-shorthand",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(ok.status.code(), Some(1), "{}", stderr(&ok));
}

/// An undetected version is not permission to assume the newest one.
#[test]
fn an_undetected_ruby_version_holds_the_rule_back() {
    let dir = fixture("a = { x: x }\n");
    let out = rwr(&[
        "check",
        "style/hash-shorthand",
        dir.path().to_str().unwrap(),
    ]);
    let err = stderr(&out);
    assert!(err.contains("none was detected"), "{err}");
    assert!(err.contains("--ruby"), "says how to answer it: {err}");

    let forced = rwr(&[
        "check",
        "style/hash-shorthand",
        dir.path().to_str().unwrap(),
        "--ruby",
        "3.2",
    ]);
    assert_eq!(forced.status.code(), Some(1), "{}", stderr(&forced));
}

/// Run a git command in `dir`, failing loudly.
fn git(dir: &std::path::Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `--diff` is what makes `check` adoptable on a codebase that has never run
/// it: a rule with three pre-existing sites must not fail a change that added
/// one.
#[test]
fn diff_scoping_ignores_pre_existing_sites() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("app.rb"),
        "def one\n  return nil\nend\n\ndef two\n  return nil\nend\n",
    )
    .expect("write");
    git(path, &["init", "-q", "--initial-branch=main", "."]);
    git(path, &["config", "user.email", "t@e.st"]);
    git(path, &["config", "user.name", "t"]);
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "base"]);

    // A third site arrives; the two already there are not this change's doing.
    std::fs::write(
        path.join("app.rb"),
        "def one\n  return nil\nend\n\ndef two\n  return nil\nend\n\ndef three\n  return nil\nend\n",
    )
    .expect("write");

    let all = rwr(&["check", "style/return-nil", path.to_str().unwrap()]);
    assert_eq!(all.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&all.stdout).contains("3 site(s)"),
        "{}",
        String::from_utf8_lossy(&all.stdout)
    );

    let scoped = rwr(&[
        "check",
        "style/return-nil",
        path.to_str().unwrap(),
        "--diff",
    ]);
    assert!(
        String::from_utf8_lossy(&scoped.stdout).contains("1 site(s)"),
        "only the added site: {}",
        String::from_utf8_lossy(&scoped.stdout)
    );
}

/// A scope decides before the suppression audit does.
///
/// The suppression `retain` ran first, so a directive outside `--diff` was
/// counted as having accepted a finding the run was never going to report. A
/// `--diff` gate's acceptance count was the whole file's rather than the
/// change's -- and that count is the one number in the report a reviewer is
/// meant to act on.
///
/// Out of scope is out of the audit in both directions: not accepted, and not
/// stale either, because the finding it accepts is still there.
#[test]
fn the_suppression_audit_respects_the_run_scope() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    let base =
        "def old\n  return nil  # rwr:ignore style/return-nil\nend\n\ndef untouched\n  1\nend\n";
    std::fs::write(path.join("app.rb"), base).expect("write");
    git(path, &["init", "-q", "--initial-branch=main", "."]);
    git(path, &["config", "user.email", "t@e.st"]);
    git(path, &["config", "user.name", "t"]);
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "base"]);

    // Only line 6 changes. The directive at line 2 is nowhere near it.
    std::fs::write(path.join("app.rb"), base.replace("  1\n", "  2\n")).expect("write");

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "style/return-nil", ".", "--diff", "-j"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(
        doc["suppressed"].as_array().map(Vec::len),
        Some(0),
        "an acceptance outside the diff is not this run's: {doc}"
    );
    assert_eq!(
        doc["stale_suppressions"].as_array().map(Vec::len),
        Some(0),
        "nor is the directive stale -- its finding is still there: {doc}"
    );

    // Unscoped, the same directive is accepted and counted exactly as before.
    let whole = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "style/return-nil", ".", "-j"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    let doc: serde_json::Value = serde_json::from_slice(&whole.stdout).expect("json");
    assert_eq!(doc["suppressed"].as_array().map(Vec::len), Some(1), "{doc}");
}

/// The same question with an explicit `file:line` scope, which is the other
/// spelling of "these lines only".
#[test]
fn a_line_scope_also_bounds_the_suppression_audit() {
    let dir = fixture(
        "def old\n  return nil  # rwr:ignore style/return-nil\nend\n\ndef other\n  return nil\nend\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "style/return-nil", "fixture.rb:5-7", "-j"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(doc["suppressed"].as_array().map(Vec::len), Some(0), "{doc}");
    assert_eq!(
        doc["stale_suppressions"].as_array().map(Vec::len),
        Some(0),
        "{doc}"
    );
}

/// Overlapping path arguments name one tree, not two.
///
/// `rwr rewrite all w.rb w.rb` reported "rewrote 1 site(s)" twice, and
/// `rwr check all z.rb .` counted every file in the repo twice -- including the
/// suppression audit, so the number a reviewer acts on doubled. The union of
/// two overlapping path sets has one unambiguous answer, so this is
/// deduplicated rather than refused: nothing is being guessed at.
#[test]
fn overlapping_paths_are_walked_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::create_dir_all(path.join("app/models")).expect("mkdir");
    std::fs::write(
        path.join("app/models/m.rb"),
        "def m\n  return nil  # rwr:ignore style/return-nil\nend\ndef n\n  return nil\nend\n",
    )
    .expect("write");

    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(args)
            .current_dir(path)
            .output()
            .expect("binary runs");
        serde_json::from_slice::<serde_json::Value>(&out.stdout).expect("json")
    };

    for paths in [
        // The same file named twice.
        vec!["app/models/m.rb", "app/models/m.rb"],
        // A file and the root that holds it, spelled differently.
        vec!["app/models/m.rb", "."],
        // A directory and a directory inside it.
        vec!["app", "app/models"],
    ] {
        let mut args = vec!["check", "style/return-nil"];
        args.extend(paths.iter().copied());
        args.push("-j");
        let doc = run(&args);
        assert_eq!(
            doc["changed"].as_array().map(Vec::len),
            Some(1),
            "one file, once: {paths:?} -> {doc}"
        );
        assert_eq!(doc["changed"][0]["sites"], 1, "{paths:?} -> {doc}");
        assert_eq!(
            doc["suppressed"].as_array().map(Vec::len),
            Some(1),
            "the audit doubles with the walk: {paths:?} -> {doc}"
        );
    }
}

/// `--since main` is `main...HEAD`, not `main..HEAD`. Two-dot reports whatever
/// the base gained meanwhile as though this branch had written it.
#[test]
fn a_named_base_excludes_what_the_base_gained() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(path.join("app.rb"), "def one\n  1\nend\n").expect("write");
    git(path, &["init", "-q", "--initial-branch=main", "."]);
    git(path, &["config", "user.email", "t@e.st"]);
    git(path, &["config", "user.name", "t"]);
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "base"]);

    git(path, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(path.join("mine.rb"), "def mine\n  return nil\nend\n").expect("write");
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "mine"]);

    // Meanwhile main gains a violation of its own.
    git(path, &["checkout", "-q", "main"]);
    std::fs::write(path.join("theirs.rb"), "def theirs\n  return nil\nend\n").expect("write");
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "theirs"]);
    git(path, &["checkout", "-q", "feature"]);

    let out = rwr(&[
        "check",
        "style/return-nil",
        path.to_str().unwrap(),
        "--since",
        "main",
    ]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("mine.rb"), "{text}");
    assert!(
        !text.contains("theirs.rb"),
        "main's own work is not this branch's: {text}"
    );
}

/// The bug the split exists to make unrepresentable: as `--diff [<REV>]`, a
/// following path was swallowed as the revision and `app.rb...` was handed to
/// git. `--diff` now takes no value, so a path after it is a path.
#[test]
fn a_path_after_diff_is_a_path() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(path.join("app.rb"), "def one\n  1\nend\n").expect("write");
    git(path, &["init", "-q", "--initial-branch=main", "."]);
    git(path, &["config", "user.email", "t@e.st"]);
    git(path, &["config", "user.name", "t"]);
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "base"]);
    std::fs::write(path.join("app.rb"), "def one\n  return nil\nend\n").expect("write");

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "style/return-nil", "--diff", "app.rb"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("1 site(s)"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// `--since main` is commit-to-commit, so uncommitted work sits outside it.
/// With `--diff` the range runs from the merge base to the working tree, which
/// is the only spelling that covers both.
#[test]
fn since_with_diff_reaches_uncommitted_work() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(path.join("app.rb"), "def one\n  1\nend\n").expect("write");
    git(path, &["init", "-q", "--initial-branch=main", "."]);
    git(path, &["config", "user.email", "t@e.st"]);
    git(path, &["config", "user.name", "t"]);
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "base"]);

    git(path, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(path.join("committed.rb"), "def a\n  return nil\nend\n").expect("write");
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "committed"]);
    std::fs::write(
        path.join("app.rb"),
        "def one\n  1\nend\n\ndef b\n  return nil\nend\n",
    )
    .expect("write");

    let since = rwr(&[
        "check",
        "style/return-nil",
        path.to_str().unwrap(),
        "--since",
        "main",
    ]);
    let text = String::from_utf8_lossy(&since.stdout);
    assert!(text.contains("committed.rb"), "{text}");
    assert!(!text.contains("app.rb"), "commit-to-commit: {text}");

    let both = rwr(&[
        "check",
        "style/return-nil",
        path.to_str().unwrap(),
        "--since",
        "main",
        "--diff",
    ]);
    let text = String::from_utf8_lossy(&both.stdout);
    assert!(text.contains("committed.rb"), "{text}");
    assert!(text.contains("app.rb"), "the working tree too: {text}");
}

/// `git diff` cannot see a file it is not tracking, so a brand-new file full of
/// violations reported as a clean tree -- the pre-commit case failing exactly
/// when the change is largest.
#[test]
fn a_brand_new_file_is_in_the_uncommitted_scope() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(path.join("app.rb"), "def one\n  1\nend\n").expect("write");
    git(path, &["init", "-q", "--initial-branch=main", "."]);
    git(path, &["config", "user.email", "t@e.st"]);
    git(path, &["config", "user.name", "t"]);
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "base"]);

    std::fs::write(path.join("brand_new.rb"), "def b\n  return nil\nend\n").expect("write");

    let out = rwr(&[
        "check",
        "style/return-nil",
        path.to_str().unwrap(),
        "--diff",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("brand_new.rb"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// A typo'd path used to walk nothing and exit 0 -- in CI, a green gate that
/// checked no files at all.
#[test]
fn a_path_that_does_not_exist_is_an_error() {
    let dir = fixture("def a\n  return nil\nend\n");
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "style/return-nil", "typo-dir"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("no such path"), "{}", stderr(&out));
}

/// `file.rb:3-15` scopes to those lines -- the form rwr already prints, pasted
/// back in.
#[test]
fn a_line_range_scopes_the_run() {
    let dir = fixture("def one\n  return nil\nend\n\ndef two\n  return nil\nend\n");
    let run = |arg: &str| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(["check", "style/return-nil", arg])
            .current_dir(dir.path())
            .output()
            .expect("binary runs")
    };

    let all = run("fixture.rb");
    assert!(
        String::from_utf8_lossy(&all.stdout).contains("2 site(s)"),
        "{}",
        String::from_utf8_lossy(&all.stdout)
    );

    let scoped = run("fixture.rb:1-3");
    assert!(
        String::from_utf8_lossy(&scoped.stdout).contains("1 site(s)"),
        "only the first def: {}",
        String::from_utf8_lossy(&scoped.stdout)
    );

    // A single line is a range of one.
    let one = run("fixture.rb:6");
    assert!(
        String::from_utf8_lossy(&one.stdout).contains("1 site(s)"),
        "{}",
        String::from_utf8_lossy(&one.stdout)
    );

    // Two ways to say which lines is a refusal, not a silent precedence rule.
    let both = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "style/return-nil", "fixture.rb:1-3", "--diff"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    assert_eq!(both.status.code(), Some(2), "{}", stderr(&both));
}

/// Outside a repository, `--diff` has no answer -- and "no lines changed" and
/// "git could not tell me" must not produce the same clean exit.
#[test]
fn diff_outside_a_repository_is_an_error() {
    let dir = fixture("def a\n  return nil\nend\n");
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "style/return-nil", ".", "--diff"])
        .current_dir(dir.path())
        .env("GIT_CEILING_DIRECTORIES", dir.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
}

/// A rule's `contains:` sub-patterns are its own, wherever it sits in the set.
///
/// The ERB pass built every rule's criteria from the *first* rule's sub-pattern
/// map, so a set whose second rule used `contains:` silently matched nothing in
/// templates -- while the identical rule matched the identical code in a `.rb`
/// file, and alone in a set of one.
#[test]
fn a_contains_rule_reaches_templates_from_any_position() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("rules.yml"),
        "- id: first\n  \
           description: Matches nothing here.\n  \
           match: never_called($Z)\n  \
           where:\n    $Z: { contains: nothing_at_all }\n  \
           rewrite: gone($Z)\n\
         - id: second\n  \
           description: Log calls that mention a widget.\n  \
           match: log($M)\n  \
           where:\n    $M: { contains: widget }\n  \
           rewrite: audit($M)\n",
    )
    .expect("write");
    std::fs::write(
        path.join("page.erb"),
        "<div>\n  <% log(widget.name) %>\n</div>\n",
    )
    .expect("write");
    std::fs::write(path.join("plain.rb"), "log(widget.name)\n").expect("write");

    let rules = path.join("rules.yml");
    let run = |target: &str| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(["check", rules.to_str().unwrap(), target])
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    // The same rule, the same call, in the two file kinds.
    let ruby = run("plain.rb");
    assert_eq!(ruby.status.code(), Some(1), "{}", stderr(&ruby));
    let erb = run("page.erb");
    assert_eq!(
        erb.status.code(),
        Some(1),
        "the template too: {}",
        String::from_utf8_lossy(&erb.stdout)
    );
    assert!(
        String::from_utf8_lossy(&erb.stdout).contains("page.erb"),
        "{}",
        String::from_utf8_lossy(&erb.stdout)
    );
}

/// ERB is parsed and Haml is searched, and the report distinguishes them.
///
/// A Rails app keeps a large share of its call sites in templates, and a rename
/// that misses them under-reports -- the dangerous direction (Q11).
#[test]
fn erb_is_parsed_and_haml_is_searched() {
    let dir = fixture("class Account\n  def display_name; 1; end\nend\n");
    std::fs::write(
        dir.path().join("show.html.erb"),
        "<%= account.display_name %>\n",
    )
    .expect("write");
    std::fs::write(dir.path().join("index.haml"), "= account.display_name\n").expect("write");
    let rule = dir.path().join("r.yml");
    std::fs::write(&rule, "method: Account#display_name\nrename: full_name\n").expect("write");

    let out = rwr(&[
        "check",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    let err = stderr(&out);
    // ERB is parsed: its tags stitch into a Ruby program, so the call site is
    // real evidence and appears in the account proper.
    assert!(err.contains("show.html.erb"), "the ERB call site: {err}");
    // Haml is not, so it falls back to a text search that says it is weaker.
    assert!(err.contains("index.haml"), "the Haml call site: {err}");
    assert!(err.contains("found by text search"), "{err}");
    assert!(
        err.contains("1 template file(s)"),
        "only Haml fell back: {err}"
    );
}

/// A `.rake` file is Ruby, and was invisible until it was not.
#[test]
fn rake_files_are_searched() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        dir.path().join("db.rake"),
        "task :x do\n  return nil\nend\n",
    )
    .expect("write");

    let out = rwr(&["return nil", dir.path().to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("db.rake"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// The failure the refusal contract cannot catch: a rule that renames across
/// two classes at exit 0, because there is no conflict to detect (Q10).
#[test]
fn a_rename_across_two_classes_warns() {
    let dir = fixture(
        "class Account\n  def display_name; 1; end\nend\n         class Company\n  def display_name; 2; end\nend\n         account = Account.new\ncompany = Company.new\n         account.display_name\ncompany.display_name\n",
    );
    let loose = dir.path().join("loose.yml");
    std::fs::write(&loose, "match: $R.display_name\nrewrite: $R.full_name\n").expect("write");

    let out = rwr(&[
        "check",
        loose.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    let err = stderr(&out);
    assert!(err.contains("2 different classes"), "{err}");
    assert!(err.contains("Account"), "{err}");
    assert!(err.contains("Company"), "{err}");

    // Saying which class was meant is the fix, and silences it.
    let narrow = dir.path().join("narrow.yml");
    std::fs::write(
        &narrow,
        "match: $R.display_name\nwhere:\n  $R:\n    type: Account\nrewrite: $R.full_name\n",
    )
    .expect("write");
    let scoped = rwr(&[
        "check",
        narrow.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    assert!(
        !stderr(&scoped).contains("different classes"),
        "{}",
        stderr(&scoped)
    );

    // `check` writes nothing, so it has not rewritten anything either.
    assert!(err.contains("would rewrite receivers"), "{err}");
}

/// The cross-class warning is about a rename reaching further than it meant
/// to. A rule with no `rewrite:` renames nothing, so it had no business
/// raising it -- and it did so in the past tense, naming whatever
/// `receiver_class` made of receivers that never needed resolving (`INDEXES`,
/// a constant holding an array, reported as a class).
#[test]
fn a_finding_rule_does_not_warn_about_renaming() {
    let dir = fixture(
        "class Account\n  def display_name; 1; end\nend\n         class Company\n  def display_name; 2; end\nend\n         account = Account.new\ncompany = Company.new\n         account.display_name\ncompany.display_name\n",
    );
    let lint = dir.path().join("lint.yml");
    std::fs::write(
        &lint,
        "id: t/lint\ndescription: worth a look\nmatch: $R.display_name\n",
    )
    .expect("write");

    let out = rwr(&[
        "check",
        lint.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    let err = stderr(&out);
    assert!(!err.contains("different classes"), "{err}");
    assert!(!err.contains("rewrote"), "{err}");
    // It still reports the findings; only the warning is gone.
    assert_eq!(out.status.code(), Some(1), "{err}");
}

/// A machine consumer needs to know what produced the document it is parsing,
/// especially across a shape change.
#[test]
fn structured_output_names_its_own_shape() {
    let dir = fixture("def a\n  return nil\nend\n");
    for args in [
        vec![
            "check",
            "style/return-nil",
            dir.path().to_str().unwrap(),
            "-j",
        ],
        vec!["return nil", dir.path().to_str().unwrap(), "-j"],
    ] {
        let out = rwr(&args);
        let text = String::from_utf8_lossy(&out.stdout);
        let doc: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert!(doc.is_object(), "a document, not a list of one: {text}");
        // One version across the CLI contract, not one per command: field
        // names are shared, so a consumer branches on a single number. 3 added
        // `rejections`; 4 added `unparsed`; 5 added the `dynamic` residue
        // context and made `residue` absent when no name moved; 6 gave `find`
        // the accounting `check` had and added `unreadable` and
        // `unknown_suppressions` to both; 7 made `find` multi-language, with
        // `lang` on every row; 8 gave `check` the same; 9 added `refused`.
        assert_eq!(doc["schema"], 9, "{text}");
        assert_eq!(doc["rwr_version"], env!("CARGO_PKG_VERSION"), "{text}");
    }
}

/// A rule that only rewrites call sites has nothing to be incomplete about.
///
/// `$R.gsub($F, $T)` -> `$R.tr($F, $T)` is shaped exactly like a rename -- a
/// literal name applied to metavariables -- but `String#gsub` still exists
/// afterwards, so every `.gsub` it declined to rewrite is fine. Reporting them
/// as unaccounted-for was a false claim, found by a real run.
#[test]
fn a_call_site_rewrite_reports_no_residue() {
    let dir = fixture("a = s.gsub(\"-\", \"_\")\nb = s.gsub(\"hello\", \"world\")\n");
    let out = rwr(&[
        "check",
        "performance/string-replacement",
        dir.path().to_str().unwrap(),
        "--unsafe",
    ]);
    let err = stderr(&out);
    assert!(!err.contains("could not account for"), "{err}");
}

/// With several renames in one run, an unlabelled block leaves the reader to
/// guess which rule an occurrence belongs to -- and a real run guessed wrong.
#[test]
fn residue_names_the_rule_it_belongs_to() {
    let dir = fixture(
        "class Account\n  def display_name; 1; end\nend\n         class Company\n  def legal_name; 2; end\nend\n         class AccountSerializer\n  delegate :display_name, to: :account\nend\n         class CompanySerializer\n  delegate :legal_name, to: :company\nend\n",
    );
    let pack = dir.path().join("pack");
    std::fs::create_dir_all(&pack).expect("mkdir");
    std::fs::write(
        pack.join("rename-account.yml"),
        "method: Account#display_name\nrename: full_name\n",
    )
    .expect("write");
    std::fs::write(
        pack.join("rename-company.yml"),
        "method: Company#legal_name\nrename: registered_name\n",
    )
    .expect("write");

    let out = rwr(&[
        "check",
        pack.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    let err = stderr(&out);
    // Both rules report: scoping every rule by the *set's* first class dropped
    // the second rule's account entirely.
    assert!(err.contains("[rename-account]"), "{err}");
    assert!(err.contains("[rename-company]"), "{err}");
}

/// The point of parsing ERB rather than searching it: rwr can rewrite through
/// a template and leave the HTML exactly where it was.
#[test]
fn a_rewrite_reaches_inside_erb() {
    let dir = fixture("class Account\n  def display_name; 1; end\nend\n");
    let view = dir.path().join("show.html.erb");
    std::fs::write(
        &view,
        "<h1><%= @account.display_name %></h1>\n         <% @accounts.each do |account| %>\n         <li><%= account.display_name %></li>\n         <% end %>\n",
    )
    .expect("write");
    let rule = dir.path().join("r.yml");
    std::fs::write(&rule, "match: $R.display_name\nrewrite: $R.full_name\n").expect("write");

    let out = rwr(&[
        "rewrite",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let after = std::fs::read_to_string(&view).expect("read");
    assert_eq!(
        after,
        "<h1><%= @account.full_name %></h1>\n         <% @accounts.each do |account| %>\n         <li><%= account.full_name %></li>\n         <% end %>\n",
        "both call sites rewritten, every byte of HTML untouched"
    );
}

/// Deletion takes the whole unit: the match, the comments above it, its line,
/// and one of the blank lines that separated it from its neighbours.
#[test]
fn delete_removes_a_definition_and_its_comment() {
    let dir = fixture(
        "class Widget\n  def keep_me\n    1\n  end\n\n           # a comment on the doomed method\n  def remove_me\n    2\n  end\n\n           def also_keep\n    3\n  end\nend\n",
    );
    let out = rwr(&[
        "rewrite",
        "def remove_me; $B; end",
        dir.path().to_str().unwrap(),
        "-d",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    assert_eq!(
        after,
        "class Widget\n  def keep_me\n    1\n  end\n\n           def also_keep\n    3\n  end\nend\n",
        "comment gone, spacing unchanged"
    );
}

/// A doc block is part of the method, however many lines it runs to -- and the
/// comment belonging to the *neighbour* is not.
#[test]
fn delete_takes_the_whole_doc_block() {
    let dir = fixture(
        "class Widget\n  # Keep this one.\n  def keep; 1; end\n\n           # Computes the legacy total.\n  #\n  # @return [Integer]\n           # @deprecated\n  def legacy_total(x)\n    x * 2\n  end\n\n           def after; 3; end\nend\n",
    );
    let out = rwr(&[
        "rewrite",
        "def legacy_total($A); $B; end",
        dir.path().to_str().unwrap(),
        "-d",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    assert_eq!(
        after,
        "class Widget\n  # Keep this one.\n  def keep; 1; end\n\n           def after; 3; end\nend\n"
    );
}

/// `-d` is a name for the empty template; `-r ''` and `rewrite: ''` mean the
/// same thing, because one mechanism is easier to trust than three.
#[test]
fn every_spelling_of_deletion_agrees() {
    let expected = "class W\n  def a; 1; end\n\n  def b; 3; end\nend\n";
    for args in [vec!["-d"], vec!["-r", ""]] {
        let dir =
            fixture("class W\n  def a; 1; end\n\n  def doomed; 2; end\n\n  def b; 3; end\nend\n");
        let mut call = vec![
            "rewrite",
            "def doomed; $B; end",
            dir.path().to_str().unwrap(),
        ];
        call.extend(args);
        let out = rwr(&call);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read"),
            expected
        );
    }
}

/// Deleting a sub-expression is not deletion. `x = a.name` would become `x = `
/// and swallow the line below into `x = y`, which still parses -- the clean,
/// confident, wrong rewrite this design exists to prevent.
#[test]
fn delete_refuses_a_partial_match() {
    let dir = fixture("def go\n  x = a.display_name\n  y = 2\nend\n");
    let before = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");

    let out = rwr(&[
        "rewrite",
        "$R.display_name",
        dir.path().to_str().unwrap(),
        "-d",
    ]);
    assert_eq!(out.status.code(), Some(5), "refused: {}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read"),
        before,
        "a refusal leaves the file alone"
    );
}

/// YAML's flow mapping reads better than three indented lines, but inside
/// `{ ... }` a comma belongs to YAML -- so `{ contains: log($A, $B) }` arrives
/// as `log($A`. That must be loud: it had been swallowed, leaving a rule that
/// ran clean and matched nothing.
#[test]
fn a_pattern_yaml_truncated_refuses_loudly() {
    let dir = fixture("log(a, b)\n");
    let rule = dir.path().join("r.yml");
    std::fs::write(
        &rule,
        "match: $R\nwhere:\n  $R: { contains: log($A, $B) }\n",
    )
    .expect("write");

    let out = rwr(&[
        "check",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    // The cause, not just the symptom: serde reports it as an unknown field,
    // which describes what YAML did without saying why.
    assert!(stderr(&out).contains("Quote it"), "{}", stderr(&out));

    // Quoted, the same rule works -- and flow style needs no quotes at all
    // when the pattern holds none of YAML's structural characters.
    std::fs::write(
        &rule,
        "match: $R\nwhere:\n  $R: { contains: \"log($A, $B)\" }\n",
    )
    .expect("write");
    let ok = rwr(&[
        "check",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    assert_ne!(ok.status.code(), Some(3), "{}", stderr(&ok));
}

/// A template whose tags do not stitch into valid Ruby is not silently skipped.
///
/// It falls back to the text search, which says it is weaker -- the one thing
/// that must not happen is for the file to vanish from the account, because
/// then a rename under-reports and says nothing about it.
#[test]
fn an_unstitchable_template_falls_back_to_text() {
    let dir = fixture("class Account\n  def display_name; 1; end\nend\n");
    // `end` with nothing opened: valid ERB, not valid Ruby.
    std::fs::write(
        dir.path().join("broken.html.erb"),
        "<% end %>\n<p><%= account.display_name %></p>\n",
    )
    .expect("write");
    let rule = dir.path().join("r.yml");
    std::fs::write(&rule, "method: Account#display_name\nrename: full_name\n").expect("write");

    let out = rwr(&[
        "check",
        rule.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    let err = stderr(&out);
    assert!(err.contains("found by text search"), "{err}");
    assert!(err.contains("broken.html.erb"), "{err}");
}

/// Completions, and `--completions` on its own uses the shell you are in --
/// naming your own shell to a tool already running inside it is friction
/// nobody reports and everybody feels.
#[test]
fn completions_generate_and_default_to_the_current_shell() {
    for shell in ["bash", "zsh", "fish"] {
        let out = rwr(&["--completions", shell]);
        assert_eq!(out.status.code(), Some(0), "{shell}: {}", stderr(&out));
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("rwr"),
            "{shell} script does not mention the binary"
        );
    }

    let guessed = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .arg("--completions")
        .env("SHELL", "/bin/zsh")
        .output()
        .expect("binary runs");
    assert_eq!(guessed.status.code(), Some(0), "{}", stderr(&guessed));
    assert!(
        String::from_utf8_lossy(&guessed.stdout).contains("#compdef"),
        "should have produced a zsh script"
    );

    // A shell it cannot name is a usage error saying what to pass, not a
    // silent empty script that looks like it worked.
    let unknown = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .arg("--completions")
        .env("SHELL", "/opt/nonesuch")
        .output()
        .expect("binary runs");
    assert_eq!(unknown.status.code(), Some(2), "{}", stderr(&unknown));
    assert!(
        stderr(&unknown).contains("--completions bash"),
        "{}",
        stderr(&unknown)
    );
}

/// No arguments is a usage error, not a silent no-op.
#[test]
fn bare_invocation_explains_itself() {
    let out = rwr(&[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("--help"), "{}", stderr(&out));
}

/// A rule file carrying its own fixtures, run by `rwr test`.
fn rule_with(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write rule");
    path
}

fn test_run(dir: &std::path::Path, rule: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["test", rule.to_str().expect("utf8")])
        .current_dir(dir)
        .output()
        .expect("binary runs")
}

/// Fixtures pin what a rule does, so upgrading rwr cannot quietly change it.
#[test]
fn fixtures_pass_and_fail_on_their_own_terms() {
    let dir = tempfile::tempdir().expect("temp dir");
    let good = rule_with(
        dir.path(),
        "good.yml",
        "id: t/detect\n\
         match: $R.$SEL { |$P| $B }.first\n\
         where:\n  $SEL:\n    name: [select, find_all]\n\
         rewrite: $R.detect { |$P| $B }\n\
         tests:\n\
         \x20 - input: \"a = xs.select { |x| x.ok? }.first\\n\"\n\
         \x20   output: \"a = xs.detect { |x| x.ok? }\\n\"\n\
         \x20 - input: \"a = xs.select { |x| x.ok? }.last\\n\"\n\
         \x20   unchanged: true\n",
    );
    let out = test_run(dir.path(), &good);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let bad = rule_with(
        dir.path(),
        "bad.yml",
        "id: t/bad\nmatch: foo($A)\nrewrite: bar($A)\n\
         tests:\n\x20 - input: \"foo(1)\\n\"\n\x20   output: \"WRONG(1)\\n\"\n",
    );
    let out = test_run(dir.path(), &bad);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("-WRONG(1)") && text.contains("+bar(1)"),
        "{text}"
    );
}

/// The commonest fixture bug: a typo'd snippet. `check` skips a file that does
/// not parse, and the same behaviour here would pass every negative assertion
/// vacuously -- so a fixture fails instead.
#[test]
fn an_unparseable_snippet_fails_rather_than_passing() {
    let dir = tempfile::tempdir().expect("temp dir");
    let rule = rule_with(
        dir.path(),
        "typo.yml",
        "id: t/typo\nmatch: foo($A)\nrewrite: bar($A)\n\
         tests:\n\x20 - input: \"def broken(\\n\"\n\x20   unchanged: true\n",
    );
    let out = test_run(dir.path(), &rule);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("does not parse"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// A case runs the whole set (D69), so an earlier, wider rule can rewrite a
/// later rule's fixture. The failure names the rule that did it (D130).
#[test]
fn a_fixture_rewritten_by_another_rule_names_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let rule = rule_with(
        dir.path(),
        "shadow.yml",
        "- match: '$S.to_return(status: 200, **)'\n  \
         rewrite: '$S.to_return(**)'\n\
         - match: '$S.to_return(status: 200, **)'\n  \
         where:\n    $S:\n      name_not: [legacy]\n  \
         rewrite: '$S.to_return(**)'\n  \
         tests:\n\
         \x20   - input: \"legacy.to_return(status: 200, body: 1)\\n\"\n\
         \x20     unchanged: true\n",
    );
    let out = test_run(dir.path(), &rule);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("FAIL shadow rule 2 case 1")
            && text.contains(
                "rewritten by shadow rule 1 (`$S.to_return(status: 200, **)`), \
                 not by the rule declaring this case"
            ),
        "{text}"
    );

    let json = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["test", "shadow.yml", "--json"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    let doc: serde_json::Value = serde_json::from_slice(&json.stdout).expect("valid json");
    assert_eq!(doc["cases"][0]["rule"], "shadow rule 2");
    assert_eq!(doc["cases"][0]["rewritten_by"][0], "shadow rule 1");
}

/// A case that asserts nothing, and a category error, are rule bugs -- caught
/// before anything runs rather than passing quietly.
#[test]
fn a_case_that_asserts_nothing_is_refused() {
    let dir = tempfile::tempdir().expect("temp dir");
    for (name, body) in [
        (
            "empty.yml",
            "id: t/e\nmatch: foo($A)\nrewrite: bar($A)\n\
             tests:\n\x20 - input: \"foo(1)\\n\"\n",
        ),
        (
            "both.yml",
            "id: t/b\nmatch: foo($A)\nrewrite: bar($A)\n\
             tests:\n\x20 - input: \"foo(1)\\n\"\n\x20   output: \"bar(1)\\n\"\n\x20   unchanged: true\n",
        ),
        (
            "category.yml",
            "id: t/c\nmatch: foo($A)\nrewrite: bar($A)\n\
             tests:\n\x20 - input: \"foo(1)\\n\"\n\x20   finds: 1\n",
        ),
    ] {
        let rule = rule_with(dir.path(), name, body);
        let out = test_run(dir.path(), &rule);
        assert_eq!(out.status.code(), Some(3), "{name}: {}", stderr(&out));
    }
}

/// A pack with no fixtures must not report a green nothing -- that is the
/// failure this command exists to prevent, arriving through its own front door.
#[test]
fn a_rule_without_fixtures_is_not_a_pass() {
    let dir = tempfile::tempdir().expect("temp dir");
    let rule = rule_with(
        dir.path(),
        "none.yml",
        "id: t/n\nmatch: foo($A)\nrewrite: bar($A)\n",
    );
    let out = test_run(dir.path(), &rule);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("no fixtures"), "{}", stderr(&out));
}

/// A rule proposing no edit asserts counts instead of output.
#[test]
fn a_finding_rule_asserts_how_many_it_finds() {
    let dir = tempfile::tempdir().expect("temp dir");
    let rule = rule_with(
        dir.path(),
        "finds.yml",
        "id: t/finds\ndescription: sleep in application code.\nmatch: sleep($N)\n\
         tests:\n\
         \x20 - input: \"sleep 1\\nsleep 2\\n\"\n\x20   finds: 2\n\
         \x20 - input: \"wake 1\\n\"\n\x20   finds: 0\n",
    );
    let out = test_run(dir.path(), &rule);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

/// `-e` on a scoped run is the rule-authoring loop: one site, one reason.
///
/// The flag's own help had promised this since it shipped, and a site declined
/// by a constraint produced silence.
#[test]
fn explain_says_which_constraint_declined_a_site() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("rule.yml"),
        "id: t/widget\nmatch: $R.legacy_total\nwhere:\n  $R:\n    type: Widget\nrewrite: $R.total\n",
    )
    .expect("write");
    std::fs::write(
        path.join("app.rb"),
        "w = Widget.new\nw.legacy_total\n\ng = Gadget.new\ng.legacy_total\n\nwhatever.legacy_total\n",
    )
    .expect("write");

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(args)
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    // Scoped to the rejected line alone.
    let out = run(&["check", "rule.yml", "app.rb:5", "-e"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Gadget"), "names what it resolved to: {text}");
    // Only that line's: the scope narrows the explanations as it does matches.
    assert!(!text.contains("did not resolve"), "{text}");
    let out = run(&["check", "rule.yml", "app.rb:5", "-e", "-j"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let lines: Vec<_> = doc["rejections"]
        .as_array()
        .expect("rejections")
        .iter()
        .map(|r| r["line"].clone())
        .collect();
    assert_eq!(lines, [serde_json::json!(5)], "{doc}");

    // The distinction the report exists for: a receiver that resolved to the
    // wrong class, and one that did not resolve at all, are different problems.
    let out = run(&["check", "rule.yml", "app.rb", "-e"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("resolved to Gadget"), "{text}");
    assert!(text.contains("did not resolve"), "{text}");

    // Without -e it stays quiet: a rejection is debugging detail about a site
    // the rule correctly refused, not a blind spot.
    let out = run(&["check", "rule.yml", "app.rb"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!text.contains("declined"), "{text}");
}

/// A comment *about* the convention must not silence the site it describes.
///
/// Read end to end because the alarming half was not the parse: the finding was
/// accepted and vanished from the run, while the words after the id became rule
/// names the run then reported as unknown. A suppression that silences
/// something nobody asked it to is the one outcome this mechanism may not have.
#[test]
fn prose_mentioning_a_directive_does_not_suppress() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("rule.yml"),
        "id: style/return-nil\nmatch: return nil\nrewrite: return\n",
    )
    .expect("write");
    std::fs::write(
        path.join("app.rb"),
        "def a\n  return nil # We do not use rwr:ignore style/return-nil in this repo\nend\n",
    )
    .expect("write");

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "rule.yml", "app.rb", "-j"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid json");

    assert!(
        !doc["changed"].as_array().expect("changed").is_empty(),
        "the site is still a finding: {doc}"
    );
    assert!(
        doc["suppressed"].as_array().expect("suppressed").is_empty(),
        "nothing accepted it: {doc}"
    );
    // `in`, `this`, `repo` were reported as rules nothing has.
    assert!(
        doc["unknown_suppressions"]
            .as_array()
            .expect("unknown_suppressions")
            .is_empty(),
        "prose is not a list of rule names: {doc}"
    );
}

/// Machine consumers get the same account, with stable field names.
#[test]
fn rejections_are_structured_and_opt_in() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("rule.yml"),
        "id: t/name\nmatch: xs.$SEL { |$P| $B }.first\n\
         where:\n  $SEL: { name: [select, find_all] }\nrewrite: xs.detect { |$P| $B }\n",
    )
    .expect("write");
    std::fs::write(path.join("app.rb"), "xs.filter { |x| x.ok? }.first\n").expect("write");

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(args)
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    let out = run(&["check", "rule.yml", "app.rb", "-e", "-j"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let first = &doc["rejections"][0];
    assert_eq!(first["capture"], "$SEL");
    assert_eq!(first["constraint"], "name");
    assert_eq!(first["rule"], "t/name");

    // Absent rather than empty without the flag: nobody asked is not the same
    // as nothing was declined.
    let out = run(&["check", "rule.yml", "app.rb", "-j"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert!(doc.get("rejections").is_none(), "{doc}");
}

/// `name_not:` is the negation `name:` never had.
///
/// The alternative asked for was an ignore list -- a flag or sidecar naming
/// exceptions -- which would configure a rule from outside the rule file (D57).
/// A reviewer concluding that 118 names are genuinely unrelated has decided the
/// rule over-matches, which is a narrowing, not a suppression.
#[test]
fn name_not_excludes_without_an_ignore_list() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    // Its own fixtures carry the assertion, so the rule is checked the way a
    // user's rule would be.
    std::fs::write(
        path.join("freeze.yml"),
        "id: t/freeze\nmatch: $C = $V\n\
         where:\n  $C:\n    is: constant\n    name_not: [ALL, TYPES]\n\
         rewrite: $C = $V.freeze\n\
         tests:\n\
         \x20 - input: \"WIDGET = \\\"a\\\"\\n\"\n\x20   output: \"WIDGET = \\\"a\\\".freeze\\n\"\n\
         \x20 - input: \"ALL = \\\"b\\\"\\n\"\n\x20   unchanged: true\n\
         \x20 - input: \"TYPES = \\\"c\\\"\\n\"\n\x20   unchanged: true\n",
    )
    .expect("write");

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["test", "freeze.yml"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    // An allowlist already says which names count, so the exclusion is either
    // redundant or contradictory -- refused rather than silently intersected.
    std::fs::write(
        path.join("both.yml"),
        "id: t/both\nmatch: $C = $V\n\
         where:\n  $C:\n    name: [WIDGET]\n    name_not: [ALL]\nrewrite: $C = $V.freeze\n",
    )
    .expect("write");
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "both.yml", "."])
        .current_dir(path)
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
}

/// `# rwr:ignore <rule-id>` accepts a finding at the site, and says so.
///
/// The unit is the node, not the line: above a `def`, it covers the method.
/// Line-scoping would leave a directive sitting above a definition covering
/// nothing but its signature, which is never what anyone means -- and rwr is
/// the tool that can do better, because it has the tree.
#[test]
fn a_directive_accepts_a_finding_and_reports_that_it_did() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("app.rb"),
        "def one\n  return nil\nend\n\n\
         def two\n  return nil  # rwr:ignore style/return-nil\nend\n\n\
         # rwr:ignore style/return-nil\ndef three\n  return nil\nend\n\n\
         # rwr:ignore style/return-nil\ndef four\n  1\nend\n",
    )
    .expect("write");

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(args)
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    let out = run(&["check", "style/return-nil", "app.rb"]);
    let (stdout, err) = (String::from_utf8_lossy(&out.stdout), stderr(&out));
    assert!(
        stdout.contains("1 site(s)"),
        "only the unsuppressed one: {stdout}"
    );
    // Unconditional: a mechanism that can silence a run must never be able to
    // silence itself.
    assert!(err.contains("2 finding(s) accepted"), "{err}");

    // A directive with nothing left to accept is itself reported -- the
    // symmetry that stops this becoming a permanent monument.
    assert!(err.contains("stale"), "{err}");
    assert!(err.contains("app.rb:14"), "names the stale one: {err}");

    // `rewrite` must agree with its own preview (D29), or the preview lies.
    let out = run(&["rewrite", "style/return-nil", "app.rb"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(path.join("app.rb")).expect("read");
    assert!(after.contains("def two\n  return nil  #"), "kept: {after}");
    assert!(after.contains("def three\n  return nil"), "kept: {after}");
    assert!(after.contains("def one\n  return\n"), "rewrote: {after}");
}

/// Nested directives: the narrow one at the site takes the finding, and the
/// broad one above the class is the one reported stale.
///
/// It resolved in document order, so the class-level directive -- which always
/// precedes the site inside it -- absorbed the finding and the specific one was
/// told to delete itself. That is the comment documenting the actual exception,
/// and removing the broad one later would then have silently widened the blind
/// spot rather than narrowed it.
#[test]
fn the_narrowest_directive_takes_the_finding_and_the_broad_one_goes_stale() {
    let dir = fixture(
        "# rwr:ignore style/return-nil\nclass K\n  def m\n    \
         # rwr:ignore style/return-nil\n    return nil\n  end\nend\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "style/return-nil", "fixture.rb"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    let err = stderr(&out);
    assert!(err.contains("1 finding(s) accepted"), "{err}");
    assert!(
        err.contains("fixture.rb:1"),
        "the broad one is stale: {err}"
    );
    assert!(
        !err.contains("fixture.rb:4"),
        "the directive at the site must not be told to delete itself: {err}"
    );
}

/// A directive naming no rule cannot be checked for staleness, so it is an
/// error rather than a very effective directive.
#[test]
fn a_bare_directive_is_reported_and_suppresses_nothing() {
    let dir = fixture("def a\n  return nil  # rwr:ignore\nend\n");
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "style/return-nil", "fixture.rb"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    assert_eq!(
        out.status.code(),
        Some(1),
        "not suppressed: {}",
        stderr(&out)
    );
    assert!(stderr(&out).contains("names no rule"), "{}", stderr(&out));
}

/// Machine consumers see the suppressions too, always -- an agent reading `-j`
/// must not see a clean tree that a directive made clean.
#[test]
fn suppressions_are_always_in_structured_output() {
    let dir = fixture("def a\n  return nil  # rwr:ignore style/return-nil\nend\n");
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "style/return-nil", "fixture.rb", "-j"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(doc["suppressed"][0]["rule"], "style/return-nil");
    assert_eq!(doc["suppressed"][0]["source"], "directive");
    // Present and empty rather than absent: the run made the claim.
    assert!(doc["stale_suppressions"].is_array());
}

/// An ERB edit that cannot be made is refused, not dropped.
///
/// The template pass used to `continue` past both a `plan` refusal and a
/// cross-tag `splice` refusal -- no count, no report, no exit code -- while the
/// `.rb` path reported the same refusal and exited 5. "Never silently drop an
/// A directive may not accept half a rename.
///
/// A rename is one edit spread over a definition and its call sites. A
/// directive covering either end suppressed that end only and the other end
/// still moved, so `rewrite` wrote Ruby that raises `NoMethodError` and exited
/// **0** -- while `check` on the same tree exited 1, so a preview-then-apply CI
/// shape reported success on the apply. That is the half-applied edit DESIGN.md
/// names ast-grep for, reached through the very id `docs/suppressing.md` says
/// to write.
///
/// There is no honest partial answer, so the run refuses whole and writes
/// nothing: a refusal costs a round trip, a partial write costs a revert.
#[test]
fn a_directive_may_not_split_a_rename_in_half() {
    // Either end of the rename: on the definition, and on the call site.
    for (which, account, use_rb) in [
        (
            "on the definition",
            "class Account\n  # rwr:ignore Account#display_name\n  def display_name\n    \"x\"\n  end\nend\n",
            "a = Account.new\nputs a.display_name\n",
        ),
        (
            "on the call site",
            "class Account\n  def display_name\n    \"x\"\n  end\nend\n",
            "a = Account.new\nputs a.display_name  # rwr:ignore Account#display_name\n",
        ),
    ] {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path();
        std::fs::write(path.join("account.rb"), account).expect("write");
        std::fs::write(path.join("use.rb"), use_rb).expect("write");

        let run = |verb: &str| {
            Command::new(env!("CARGO_BIN_EXE_rwr"))
                .args([verb, "Account#display_name", "-r", "full_name", "."])
                .current_dir(path)
                .output()
                .expect("binary runs")
        };

        let out = run("rewrite");
        assert_eq!(out.status.code(), Some(5), "{which}: {}", stderr(&out));
        assert_eq!(
            std::fs::read_to_string(path.join("account.rb")).expect("read"),
            account,
            "{which}: a refusal writes nothing"
        );
        assert_eq!(
            std::fs::read_to_string(path.join("use.rb")).expect("read"),
            use_rb,
            "{which}: a refusal writes nothing"
        );
        // It names the directive, because deleting it is the way forward.
        assert!(stderr(&out).contains("rwr:ignore"), "{which}");

        // `check` is the preview of `rewrite` (D29), so it gives the same
        // answer. It used to exit 1 while the apply exited 0.
        let preview = run("check");
        assert_eq!(
            preview.status.code(),
            out.status.code(),
            "{which}: the preview must not disagree with the apply"
        );
    }
}

/// A rename refused for a directive wrote nothing, so it claims no acceptance:
/// the directive's site is reported as refused, in text and in `-j`, and not
/// also as residue, since rwr matched it.
#[test]
fn a_rename_refused_for_a_directive_claims_no_acceptance() {
    let dir = files(&[
        (
            "account.rb",
            "class Account\n  def display_name\n    \"x\"\n  end\nend\n",
        ),
        (
            "use.rb",
            "a = Account.new\nputs a.display_name  # rwr:ignore Account#display_name\n",
        ),
    ]);
    let path = dir.path().to_str().unwrap();
    let text = rwr(&["check", "Account#display_name", "-r", "full_name", path]);
    assert_eq!(text.status.code(), Some(5), "{}", stderr(&text));
    assert!(!stderr(&text).contains("accepted"), "{}", stderr(&text));
    assert!(
        !String::from_utf8_lossy(&text.stdout).contains("could not account for"),
        "{}",
        String::from_utf8_lossy(&text.stdout)
    );

    let out = rwr(&[
        "check",
        "Account#display_name",
        "-r",
        "full_name",
        path,
        "-j",
    ]);
    let doc = json(&out);
    assert_eq!(doc["suppressed"], serde_json::json!([]), "{doc}");
    assert_eq!(doc["residue"], serde_json::json!([]), "{doc}");
    assert_eq!(doc["refused"].as_array().map(Vec::len), Some(1), "{doc}");
}

/// The guard is about renames, not about directives. A rule that rewrites
/// without moving a definition has independent sites, which is exactly what a
/// directive is for -- suppressing one must go on working.
#[test]
fn a_directive_on_a_rule_that_moves_no_definition_still_suppresses() {
    let dir = fixture(
        "def a\n  return nil  # rwr:ignore style/return-nil\nend\ndef b\n  return nil\nend\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "style/return-nil", "fixture.rb"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    assert!(after.contains("return nil  #"), "suppressed: {after}");
    assert!(after.contains("def b\n  return\n"), "rewrote: {after}");
}

/// `find` reports and writes nothing, so nothing can be split: a directive
/// there still suppresses, and is still counted.
#[test]
fn find_still_honours_a_directive_on_a_rename_designator() {
    let dir = fixture(
        "class Account\n  # rwr:ignore Account#display_name\n  def display_name\n    \"x\"\n  end\nend\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["find", "Account#display_name", "fixture.rb", "-j"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    assert_ne!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(doc["suppressed"].as_array().map(Vec::len), Some(1), "{doc}");
}

/// edit" is the second first principle, and the failure DESIGN.md names ast-grep
/// and Synvert for.
#[test]
fn a_template_edit_that_cannot_be_made_is_refused() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("page.erb"),
        "<% widgets.each do |w| %>\n  <p><%= w.name %></p>\n<% end %>\n",
    )
    .expect("write");
    // A shape change, so the edit covers the whole span rather than one token --
    // and the text between those tags is HTML, not Ruby.
    std::fs::write(
        path.join("rule.yml"),
        "id: t/cross\nmatch: $R.each do |$X| $B end\nrewrite: $B\n",
    )
    .expect("write");

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "rule.yml", "page.erb"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(stderr(&out).contains("refused"), "{}", stderr(&out));

    // And `rewrite` leaves the file alone rather than applying part of a rule
    // set that could not finish.
    let before = std::fs::read_to_string(path.join("page.erb")).expect("read");
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "rule.yml", "page.erb"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(path.join("page.erb")).expect("read"),
        before,
        "a refused template keeps its bytes"
    );
}

/// The two output planes must agree about what was not read.
///
/// The JSON counted every template as skipped, including ones rwr had parsed
/// structurally -- over-claiming a blind spot in the plane an agent acts on,
/// while the text report had it right.
#[test]
fn templates_skipped_means_the_same_thing_in_both_planes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(path.join("page.erb"), "<%= account.display_name %>\n").expect("write");
    std::fs::write(
        path.join("account.rb"),
        "class Account\n  def display_name\n    @n\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(
        path.join("rename.yml"),
        "method: Account#display_name\nrename: full_name\n",
    )
    .expect("write");

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "rename.yml", ".", "-j"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(
        doc["templates_skipped"], 0,
        "the template parsed, so nothing was skipped: {doc}"
    );
}

/// The one-line rename reaches a method with a real body.
///
/// Prism carries a scope's local-variable table on the node, and
/// `generated::atoms` treated it as syntax -- so `def foo; $B; end` matched only
/// methods whose locals were identical to the pattern's, which meant methods
/// with no locals at all. The flagship feature renamed one-liners and silently
/// declined every method that assigned a variable, reporting its own definition
/// as residue. Measured on a real corpus: +3 sites of 1051, none lost.
#[test]
fn a_rename_reaches_a_method_with_locals() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("account.rb"),
        "class Account\n  def display_name\n    given = @first\n    family = @last\n    \
         \"#{given} #{family}\"\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(
        path.join("rename.yml"),
        "method: Account#display_name\nrename: full_name\n",
    )
    .expect("write");

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "rename.yml", "account.rb"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let after = std::fs::read_to_string(path.join("account.rb")).expect("read");
    assert!(after.contains("def full_name"), "renamed: {after}");
    // The body is untouched, including the locals that used to block the match.
    assert!(after.contains("given = @first"), "body preserved: {after}");
    assert!(after.contains("family = @last"), "body preserved: {after}");
}

/// The same fault reached block bodies, which is where it was costing real
/// matches: a `reverse.each do |x| ... end` whose block declared a local was
/// skipped by `performance/reverse-each`.
#[test]
fn a_block_body_with_locals_still_matches() {
    let dir = fixture("xs.reverse.each do |post|\n  seen = post.id\n  puts seen\nend\n");
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "performance/reverse-each", "fixture.rb"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
}

/// An override written with `prepend` or `refine` is reported, in a file that
/// never writes `class X < Y`.
///
/// Both are the shape E5/E8 call the dangerous one: the module's method runs
/// *instead of* the class's, so renaming only the class's definition leaves an
/// override that overrides nothing and a `super` that raises -- and everything
/// still parses. `Hierarchy::reachable_from` prefiltered candidates on the
/// inheritance shape, so `Account.prepend(Audit)` was dropped before Prism saw
/// it and neither override was reported at all.
///
/// The testbed scored this case throughout, for the wrong reason: its `prepend`
/// fixture carries a prose comment containing the words `class` and `<`, which
/// is what admitted the file. Hence the assertion here that the fixture holds
/// neither -- without it this test passes on the broken build too.
#[test]
fn a_prepended_or_refined_override_is_reported() {
    const PATCH: &str = "module AccountAudit\n  def display_name\n    super\n  end\nend\n\nmodule AccountRefinements\n  refine Account do\n    def display_name\n      super.upcase\n    end\n  end\nend\n\nAccount.prepend(AccountAudit)\n";
    assert!(
        !PATCH.contains("class") && !PATCH.contains('<'),
        "the fixture must not smuggle in the inheritance shape"
    );

    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        dir.path().join("account.rb"),
        "class Account\n  def display_name\n    \"#{first} #{last}\"\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(dir.path().join("patches.rb"), PATCH).expect("write");
    let rule = dir.path().join("rename.yml");
    std::fs::write(&rule, "method: Account#display_name\nrename: full_name\n").expect("write");

    let out = rwr(&[
        "check",
        rule.to_str().expect("utf8"),
        dir.path().to_str().expect("utf8"),
        "-j",
    ]);
    let doc: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout is one JSON document");
    let in_patches = |key: &str, want: &str| -> Vec<u64> {
        doc[key]
            .as_array()
            .expect("array")
            .iter()
            .flat_map(|entry| {
                entry["at"]
                    .as_array()
                    .map_or_else(|| vec![entry.clone()], |sites| sites.to_vec())
            })
            .filter(|r| {
                r["file"]
                    .as_str()
                    .is_some_and(|f| f.ends_with("patches.rb"))
            })
            .filter(|r| want.is_empty() || r["context"] == want)
            .filter_map(|r| r["line"].as_u64())
            .collect()
    };
    // The `prepend`ed override *is* the method that answers the call, so a
    // rename has to move it: leaving it renames the original out from under a
    // wrapper that still calls `super`, which is a NoMethodError reached through
    // a name the rename did not touch.
    assert_eq!(
        in_patches("changed", ""),
        vec![2],
        "the prepended override must be rewritten: {doc}"
    );
    // The refinement's override must not be, and must still be reported: it only
    // applies in a file that says `using`, so rewriting it would quietly route
    // calls around the refinement.
    assert_eq!(
        in_patches("residue", "definition"),
        vec![9],
        "the refined override must be reported: {doc}"
    );
}

/// Exit-code *polarity* per verb, which is what actually drifted.
///
/// `Exit::code()` pins the numbers in a unit test, and that is not the thing
/// that went wrong: three separate tables (README, docs/getting-started.md, the
/// skill) each claimed `rewrite` exits 1 when nothing matched. It never has --
/// writing nothing is not a failure -- and the `Exit` enum's own doc comment
/// carried the same false claim. A number nobody disputes is not worth a test;
/// the mapping from *situation* to code is.
#[test]
fn each_verb_keeps_its_polarity() {
    let dir = fixture("def a\n  return nil\nend\n");
    let at = dir.path().to_str().expect("utf8");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect("binary runs")
            .status
            .code()
    };

    // find: 0 matched, 1 did not. A search that finds nothing is a negative
    // result, not an error.
    assert_eq!(run(&["find", "return nil", at]), Some(0), "find, matched");
    assert_eq!(run(&["find", "nope($A)", at]), Some(1), "find, no match");

    // check inverts: a clean tree is success, so a pre-commit hook does not
    // block a commit on a rule that correctly matches nothing (D22).
    assert_eq!(
        run(&["check", "style/return-nil", at]),
        Some(1),
        "check, work to do"
    );
    assert_eq!(
        run(&["check", "performance/detect", at]),
        Some(0),
        "check, clean"
    );

    // rewrite: 0 either way. Applying edits succeeds; having none to apply also
    // succeeds.
    assert_eq!(
        run(&["rewrite", "performance/detect", at]),
        Some(0),
        "rewrite, nothing to do"
    );
    assert_eq!(
        run(&["rewrite", "style/return-nil", at]),
        Some(0),
        "rewrite, applied"
    );

    // Its one 1: a rename that moved call sites and no definition (D122). The
    // rule above is not a rename, so it can never reach this -- which is why
    // this needs its own fixture rather than another argument list.
    let split = fixture("p Widget.new.label\n");
    assert_eq!(
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(["rewrite", "Widget#label", "-r", "caption", "fixture.rb"])
            .current_dir(split.path())
            .output()
            .expect("binary runs")
            .status
            .code(),
        Some(1),
        "rewrite, rename half applied"
    );

    // And the shapes that are errors whatever the verb.
    assert_eq!(
        run(&["find", "def foo(", at]),
        Some(3),
        "unparseable pattern"
    );
    assert_eq!(
        run(&["check", "style/return-nil", "nope"]),
        Some(2),
        "no such path"
    );
}

/// A Ruby file that does not parse is named, not silently skipped.
///
/// Templates already had `templates_skipped`; Ruby that failed to parse had
/// nothing at all, so a generator template with a `.rb` extension -- or any
/// broken file -- vanished with the run still exiting 0. The same blind spot,
/// surfaced in one case and hidden in the other.
///
/// Only files that could have contributed are counted: one with no mention of
/// the name is skipped by the prefilter before anything tries to parse it, and
/// naming those would bury the report under every unparseable file in the repo.
#[test]
fn a_ruby_file_that_does_not_parse_is_reported() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("account.rb"),
        "class Account\n  def display_name\n    @n\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(
        path.join("broken.rb"),
        "class Broken\n  def display_name(\n    @n\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(
        path.join("rename.yml"),
        "method: Account#display_name\nrename: full_name\n",
    )
    .expect("write");

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(args)
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    let out = run(&["check", "rename.yml", ".", "-j"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let unparsed = doc["unparsed"].as_array().expect("always present");
    assert_eq!(unparsed.len(), 1, "{doc}");
    assert!(
        unparsed[0]
            .as_str()
            .is_some_and(|f| f.ends_with("broken.rb")),
        "{doc}"
    );

    // Unconditional, like every other blind-spot count -- not behind `-e`.
    let out = run(&["check", "rename.yml", "."]);
    assert!(stderr(&out).contains("did not parse"), "{}", stderr(&out));

    // A broken file with no mention of the name cannot contribute, so it is not
    // named: the prefilter declines it before parsing is attempted.
    std::fs::write(path.join("unrelated.rb"), "class Other\n  def nope(\nend\n").expect("write");
    let out = run(&["check", "rename.yml", ".", "-j"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(
        doc["unparsed"].as_array().expect("present").len(),
        1,
        "{doc}"
    );
}

/// A rename refuses a file where a refinement of the target is active.
///
/// The wrong rewrite this prevents produces working code with changed
/// behaviour, which is the only unrecoverable outcome rwr has. Renaming
/// `Account#display_name` in a file that says `using AccountRefinements`
/// rewrites the call to `full_name`; afterwards `Account#full_name` exists, the
/// refinement still defines `display_name`, and the call quietly stops going
/// through the refinement. No error, no failing parse, no failing spec -- the
/// refined behaviour simply stops happening.
///
/// The refusal is scoped to *activation*, not to the refinement's existence: a
/// refinement nobody `using`s is inert, so a call really does reach the class
/// and renaming it is correct.
#[test]
fn an_active_refinement_refuses_rather_than_routing_around_itself() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    let body = "class Account\n  def display_name\n    @n\n  end\nend\n\n\
                module AccountRefinements\n  refine Account do\n    def display_name\n\
                \x20     super.upcase\n    end\n  end\nend\n\n";
    std::fs::write(
        path.join("rename.yml"),
        "method: Account#display_name\nrename: full_name\n",
    )
    .expect("write");

    let run = |file: &str| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(["rewrite", "rename.yml", file])
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    // Activated: refuse, and leave every byte alone.
    let active = format!("{body}using AccountRefinements\n\nputs Account.new.display_name\n");
    std::fs::write(path.join("active.rb"), &active).expect("write");
    let out = run("active.rb");
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(stderr(&out).contains("refines Account"), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(path.join("active.rb")).expect("read"),
        active,
        "a refused file keeps its bytes"
    );

    // Defined but never activated: the refinement is inert, so the call reaches
    // the class and the rename is correct.
    let inert = format!("{body}puts Account.new.display_name\n");
    std::fs::write(path.join("inert.rb"), &inert).expect("write");
    let out = run("inert.rb");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(path.join("inert.rb")).expect("read");
    assert!(after.contains("Account.new.full_name"), "{after}");
    // And the refinement's own definition is still reported, not rewritten.
    assert!(after.contains("    def display_name\n"), "{after}");
}

/// A rewrite that would collide with an existing local refuses.
///
/// The only failure mode in this codebase that produces *working* code with
/// changed behaviour. Renaming `display_name -> full_name` where `full_name` is
/// already a local yields `full_name = full_name if profile?`: a self-assignment
/// that quietly evaluates to the local's current value. It parses, it runs,
/// `verify`'s reparse passes, and nothing reports it. Refuse instead.
///
/// Scoped per Ruby scope, not per file: locals belong to the method that
/// declares them, so a `full_name` in one method must not block a rewrite in
/// another. Refusing the file would be safe and far too blunt -- the anchor of a
/// rename is usually a short, ordinary name.
#[test]
fn a_rewrite_that_would_shadow_a_local_refuses() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("rename.yml"),
        "method: Account#display_name\nrename: full_name\n",
    )
    .expect("write");
    let run = |file: &str| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(["rewrite", "rename.yml", file])
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    let colliding = "class Account\n  def display_name\n    @n\n  end\n\n  \
        def summary\n    full_name = \"unknown\"\n    full_name = display_name if profile?\n    \
        full_name\n  end\nend\n";
    std::fs::write(path.join("collide.rb"), colliding).expect("write");
    let out = run("collide.rb");
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(stderr(&out).contains("already a local"), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(path.join("collide.rb")).expect("read"),
        colliding,
        "a refused file keeps its bytes"
    );

    // The same name, declared in a method the rename does not touch, blocks
    // nothing.
    std::fs::write(
        path.join("elsewhere.rb"),
        "class Account\n  def display_name\n    @n\n  end\n\n  \
         def unrelated\n    full_name = \"x\"\n    full_name\n  end\n\n  \
         def label\n    display_name.upcase\n  end\nend\n",
    )
    .expect("write");
    let out = run("elsewhere.rb");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(path.join("elsewhere.rb")).expect("read");
    assert!(after.contains("def full_name"), "{after}");
    assert!(after.contains("full_name.upcase"), "{after}");
}

/// Sorbet signatures narrow a receiver, end to end.
///
/// `sigs.rs` had unit tests proving signatures *parse* and nothing proving a
/// `type:` constraint uses one -- the integration was untested while the parsing
/// was well covered. D62 measured 76% of a real monolith's methods carrying a
/// signature, which makes this the highest-value resolution path in the tool.
#[test]
fn a_sorbet_signature_narrows_a_receiver() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("rule.yml"),
        "id: t/sorbet\nmatch: $R.legacy_total\nwhere:\n  $R:\n    type: Account\nrewrite: $R.total\n",
    )
    .expect("write");
    let run = |file: &str| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(["check", "rule.yml", file])
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    // Resolved through *two* signatures: `widget` returns Widget, whose `owner`
    // returns Account. Neither receiver is a constructor or a constant.
    std::fs::write(
        path.join("chain.rb"),
        "# typed: true\nclass Widget\n  extend T::Sig\n\n  sig { returns(Account) }\n  \
         def owner\n    @owner\n  end\nend\n\n\
         class Account\n  def legacy_total\n    1\n  end\nend\n\n\
         class Report\n  extend T::Sig\n\n  sig { returns(Widget) }\n  def widget\n    @w\n  end\n\n  \
         def totals\n    widget.owner.legacy_total\n  end\nend\n",
    )
    .expect("write");
    let out = run("chain.rb");
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("1 site(s)"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // A same-named method on an unrelated class stays untouched: narrowing only
    // ever narrows, and an unresolved receiver is not a match.
    std::fs::write(
        path.join("other.rb"),
        "class Other\n  def legacy_total\n    2\n  end\nend\n\nx = Other.new\nx.legacy_total\n",
    )
    .expect("write");
    assert_eq!(run("other.rb").status.code(), Some(0), "unrelated class");

    // A `T::Struct` declares typed readers with no `sig` block anywhere -- but
    // the *receiver* has to resolve first. `row` as a bare parameter has no
    // type, so the field type cannot help, and declining is correct.
    let struct_body = "# typed: true\nclass Account\n  def legacy_total\n    1\n  end\nend\n\n\
         class Row < T::Struct\n  const :account, Account\nend\n\n";
    std::fs::write(
        path.join("untyped.rb"),
        format!("{struct_body}def go(row)\n  row.account.legacy_total\nend\n"),
    )
    .expect("write");
    assert_eq!(
        run("untyped.rb").status.code(),
        Some(0),
        "an untyped receiver does not resolve, so the field type cannot apply"
    );

    // Given a receiver it can resolve, the field type carries the rest.
    std::fs::write(
        path.join("struct.rb"),
        format!("{struct_body}row = Row.new(account: Account.new)\nrow.account.legacy_total\n"),
    )
    .expect("write");
    let out = run("struct.rb");
    assert_eq!(
        out.status.code(),
        Some(1),
        "T::Struct field: {}",
        stderr(&out)
    );
}

/// A signature's type is a constant, and which class a constant names depends
/// on where it is written (D100).
///
/// Read as its last segment, `sig { returns(Helpers::Thing) }` handed the call
/// to a top-level namesake: `rwr rewrite 'Thing#display_name' -r label` moved
/// it, and the program raised `NoMethodError` on the next run. Each designator
/// must claim exactly the sites that are its own, and decline the other's
/// loudly.
#[test]
fn a_signature_type_does_not_claim_a_namesakes_method() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("helpers.rb"),
        "module Helpers\n  class Thing\n    def display_name\n      \"helper\"\n    \
         end\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(
        path.join("thing.rb"),
        "class Thing\n  def display_name\n    \"top\"\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(
        path.join("parser.rb"),
        "class Parser\n  extend T::Sig\n\n  sig { returns(Helpers::Thing) }\n  \
         def thing\n    @thing\n  end\n\n  def go\n    thing.display_name\n  end\nend\n",
    )
    .expect("write");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(args)
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    // The call is `Helpers::Thing`'s. The bare designator declines it -- and
    // says so, rather than going quiet.
    let bare = run(&["find", "Thing#display_name", "."]);
    let matched = String::from_utf8_lossy(&bare.stdout);
    assert!(
        !matched.contains("parser.rb:10"),
        "a namesake's call was claimed: {matched}"
    );
    assert!(
        stderr(&bare).contains("could not account for"),
        "declining a call must be reported: {}",
        stderr(&bare)
    );

    // And the designator that *is* that class claims it.
    let qualified = run(&["find", "Helpers::Thing#display_name", "."]);
    let qualified = String::from_utf8_lossy(&qualified.stdout);
    assert!(
        qualified.contains("parser.rb:10"),
        "the owning designator must claim it: {qualified}"
    );

    // The rewrite follows: the call stays put under the wrong name, and moves
    // under the right one.
    assert_eq!(
        run(&["rewrite", "Thing#display_name", "-r", "label", "."])
            .status
            .code(),
        Some(0)
    );
    let parser = std::fs::read_to_string(path.join("parser.rb")).expect("read");
    assert!(
        parser.contains("thing.display_name"),
        "a namesake's call was rewritten: {parser}"
    );
    assert_eq!(
        run(&["rewrite", "Helpers::Thing#display_name", "-r", "label", "."])
            .status
            .code(),
        Some(0)
    );
    let parser = std::fs::read_to_string(path.join("parser.rb")).expect("read");
    let helpers = std::fs::read_to_string(path.join("helpers.rb")).expect("read");
    assert!(parser.contains("thing.label"), "{parser}");
    assert!(helpers.contains("def label"), "{helpers}");
}

/// A signature belongs to the class that declares it, by its qualified name.
///
/// Keyed on the bare last segment, `Alpha::Parser` and `Beta::Parser` shared
/// one entry and the last file read won -- so the same line of code got a
/// different answer depending on which *other* files were in the run's path
/// set, and a `spec/` double sharing a class name was enough to trigger it.
/// The lookups were already qualified where the caller wrote a constant, so
/// the two halves also disagreed within one file.
#[test]
fn namesake_classes_do_not_share_a_signature() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("base.rb"),
        "class Widget\n  def display_name\n    \"w\"\n  end\nend\n\n\
         class Gadget\n  def display_name\n    \"g\"\n  end\nend\n",
    )
    .expect("write");
    let parser = |namespace: &str, returns: &str| {
        format!(
            "module {namespace}\n  class Parser\n    extend T::Sig\n\n    \
             sig {{ returns({returns}) }}\n    def thing\n      @thing\n    end\n\n    \
             def go\n      thing.display_name\n    end\n  end\nend\n"
        )
    };
    std::fs::write(path.join("alpha.rb"), parser("Alpha", "Widget")).expect("write");
    std::fs::write(path.join("beta.rb"), parser("Beta", "Gadget")).expect("write");
    let find = |designator: &str, args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(["find", designator])
            .args(args)
            .current_dir(path)
            .output()
            .expect("binary runs");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    // Each namespace's call answers to its own signature, and to no other.
    let gadget = find("Gadget#display_name", &["."]);
    assert!(gadget.contains("beta.rb"), "{gadget}");
    assert!(
        !gadget.contains("alpha.rb"),
        "a namesake's signature was used: {gadget}"
    );

    // And the answer does not depend on what else the run happened to see:
    // dropping the unrelated sibling file must not change beta's verdict.
    let narrowed = find("Gadget#display_name", &["beta.rb", "base.rb"]);
    assert!(narrowed.contains("beta.rb"), "{narrowed}");

    // The other half of the same key: a receiver spelled as a constant is
    // qualified, so a bare-keyed index resolved implicit self and declined the
    // explicit call to the very same method.
    std::fs::write(
        path.join("runner.rb"),
        "class Runner\n  def go\n    Alpha::Parser.new.thing.display_name\n  end\nend\n",
    )
    .expect("write");
    let widget = find("Widget#display_name", &["."]);
    assert!(
        widget.contains("alpha.rb") && widget.contains("runner.rb"),
        "one signature, two spellings of its class: {widget}"
    );
}

/// A match that rested on a Sorbet signature says which one it was.
///
/// rwr believes a `sig` over the return type the body plainly has, which is
/// the right call and one it cannot check -- so a stale signature yields a
/// match that reads like every other. `find -e` explains only rejections and
/// `--profile` prints an aggregate, so nothing used to name the site.
#[test]
fn a_match_resting_on_a_signature_says_so() {
    let dir = fixture(
        "class Widget\n  def display_name\n    \"w\"\n  end\nend\n\n\
         class Gadget\n  def display_name\n    \"g\"\n  end\nend\n\n\
         class P\n  extend T::Sig\n\n  # The signature is a lie: this returns a Gadget.\n  \
         sig { returns(Widget) }\n  def thing\n    Gadget.new\n  end\n\n  \
         sig { params(w: Widget).void }\n  def taking(w)\n    w.display_name\n  end\n\n  \
         def go\n    thing.display_name\n  end\nend\n",
    );
    let at = dir.path().to_str().expect("utf8");

    // Both the return type and the parameter type count as resting on one.
    let out = rwr(&["find", "Widget#display_name", at, "-j"]);
    let flagged: Vec<&str> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains("\"via\""))
        .map(|_| "signature")
        .collect();
    assert_eq!(flagged.len(), 2, "{}", String::from_utf8_lossy(&out.stdout));

    // The definition itself rests on nothing, and the text report names the
    // sites rather than merely counting them.
    let out = rwr(&["find", "Widget#display_name", at]);
    assert!(
        stderr(&out).contains("2 of 3 site(s) matched because a Sorbet signature"),
        "{}",
        stderr(&out)
    );
}

/// A block parameter is a fresh binding, whatever its name meant outside.
///
/// The outer binding was carried straight into the block, so
/// `[Gadget.new].each { |t| t.display_name }` was claimed for whatever `t`
/// was before it -- and a rename moved the call on an object that never had
/// the method. What the block's `t` actually is, rwr cannot say, so the site
/// belongs in residue: the fix only ever *removes* a binding, which is why it
/// can decline a match but never claim a different class's.
///
/// A signature makes this worse rather than causing it -- the second fixture
/// reproduces it from a plain assignment -- but `params` is the only thing
/// that resolves a bare parameter at all, so every signed parameter is a new
/// name a block can shadow.
#[test]
fn a_block_parameter_shadows_the_name_it_reuses() {
    let classes = "class Widget\n  def display_name\n    \"w\"\n  end\nend\n\n\
                   class Gadget\n  def display_name\n    \"g\"\n  end\nend\n\n";
    let shadowing = "    [Gadget.new].each do |t|\n      t.display_name\n    end\n  end\nend\n";
    let signed = format!(
        "{classes}class Runner\n  extend T::Sig\n\n  sig {{ params(t: Widget).void }}\n  \
         def go(t)\n{shadowing}"
    );
    let assigned = format!("{classes}class Runner\n  def go\n    t = Widget.new\n{shadowing}");

    for (label, source) in [("signature", signed), ("assignment", assigned)] {
        let dir = fixture(&source);
        let at = dir.path().to_str().expect("utf8");
        let out = rwr(&["find", "Widget#display_name", at]);
        assert!(
            !String::from_utf8_lossy(&out.stdout).contains("t.display_name"),
            "{label}: a block's own `t` was claimed for the outer one: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(
            stderr(&out).contains("t.display_name"),
            "{label}: an unresolved receiver must be reported: {}",
            stderr(&out)
        );
    }
}

/// `self` names the class it sits in, spelled in full.
///
/// Read as the innermost scope entry, it was the `class << self` marker inside
/// a singleton body -- not a class name at all -- so `self.display_name` there
/// was reported as unaccounted-for while the same call one line up, written
/// without `self.`, was rewritten (FOLLOWUPS item 4).
#[test]
fn self_in_a_singleton_body_names_the_class() {
    let dir = fixture(
        "class Widget\n  class << self\n    def display_name\n      \"w\"\n    end\n\n    \
         def go\n      self.display_name\n    end\n  end\nend\n",
    );
    let out = rwr(&[
        "find",
        "Widget.display_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.lines().count() == 2,
        "the definition and its `self.` call: {text}"
    );
}

/// `inside:` means one class, by its qualified name.
///
/// Lexical nesting is *namespacing*, not membership: `class Account; class Row`
/// declares `Account::Row`, a different class that does not inherit from
/// `Account`. Matching any enclosing name meant a rule scoped to `Account`
/// rewrote code inside `Account::Row` and inside `Billing::Account` -- two
/// classes that merely share a word with the target.
///
/// A singleton body stays transparent: `class << self` opens a context, not a
/// class, so code in it is still the enclosing class's.
#[test]
fn inside_names_one_class_by_its_qualified_name() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    let source = "class Account\n  def own\n    helper(1)\n  end\n\n  \
        class Row\n    def nested\n      helper(2)\n    end\n  end\n\n  \
        class << self\n    def singleton_side\n      helper(3)\n    end\n  end\nend\n\n\
        class Account::Exporter\n  def compact\n    helper(4)\n  end\nend\n\n\
        module Billing\n  class Account\n    def other\n      helper(5)\n    end\n  end\nend\n";

    let rewrite_with = |inside: &str, file: &str| {
        std::fs::write(
            path.join("rule.yml"),
            format!(
                "id: t/inside\nmatch: helper($A)\nscope:\n  inside: {inside}\nrewrite: helped($A)\n"
            ),
        )
        .expect("write");
        std::fs::write(path.join(file), source).expect("write");
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(["rewrite", "rule.yml", file])
            .current_dir(path)
            .output()
            .expect("binary runs");
        std::fs::read_to_string(path.join(file)).expect("read")
    };

    let after = rewrite_with("Account", "a.rb");
    assert!(after.contains("helped(1)"), "its own body: {after}");
    assert!(
        after.contains("helper(2)"),
        "Account::Row is not Account: {after}"
    );
    assert!(
        after.contains("helped(3)"),
        "`class << self` is transparent: {after}"
    );
    assert!(
        after.contains("helper(4)"),
        "Account::Exporter is not Account: {after}"
    );
    assert!(
        after.contains("helper(5)"),
        "Billing::Account is not Account: {after}"
    );

    // And a qualified `inside:` reaches the class it names, and only that one.
    let after = rewrite_with("Billing::Account", "b.rb");
    assert!(after.contains("helped(5)"), "{after}");
    assert!(
        after.contains("helper(1)"),
        "the top-level Account is a different class: {after}"
    );

    let after = rewrite_with("Account::Row", "c.rb");
    assert!(after.contains("helped(2)"), "{after}");
    assert!(after.contains("helper(1)"), "{after}");
}

/// `send` with a literal name is rewritten; with a computed one it is noticed.
///
/// Two halves of one shape. `account.send(:display_name)` is as provable as
/// `account.display_name` once the receiver resolves -- the same narrowing
/// decides both -- so reporting it was declining work rwr had already shown it
/// could do safely. `send("display_#{x}")` is genuinely invisible, and saying
/// nothing about it lets a report look complete while a class dispatches on
/// names nobody can enumerate.
#[test]
fn send_is_rewritten_when_literal_and_noticed_when_not() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("rename.yml"),
        "method: Account#display_name\nrename: full_name\n",
    )
    .expect("write");
    let source = "class Account\n  def display_name\n    @n\n  end\n\n  \
        def dispatch(attr)\n    send(\"display_#{attr}\")\n  end\nend\n\n\
        a = Account.new\na.send(:display_name)\na.public_send(:display_name)\n\
        a.try(:display_name)\na.send(\"display_name\")\nunknown.send(:display_name)\n";
    std::fs::write(path.join("app.rb"), source).expect("write");

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["check", "rename.yml", "app.rb", "-j"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");

    // The computed name is noticed, scoped to the class that dispatches.
    let dynamic: Vec<&serde_json::Value> = doc["residue"]
        .as_array()
        .expect("residue")
        .iter()
        .filter(|r| r["context"] == "dynamic")
        .collect();
    assert_eq!(dynamic.len(), 1, "{doc}");

    // A receiver that does not resolve is still reported, not rewritten.
    assert!(
        doc["residue"]
            .as_array()
            .expect("residue")
            .iter()
            .any(|r| r["context"] == "symbol"
                && r["text"].as_str().is_some_and(|t| t.contains("unknown"))),
        "{doc}"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "rename.yml", "app.rb"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(path.join("app.rb")).expect("read");
    for spelling in [
        "a.send(:full_name)",
        "a.public_send(:full_name)",
        "a.try(:full_name)",
        "a.send(\"full_name\")",
    ] {
        assert!(after.contains(spelling), "{spelling} missing from: {after}");
    }
    assert!(
        after.contains("unknown.send(:display_name)"),
        "an unresolved receiver keeps its bytes: {after}"
    );
}

/// An empty residue list would mean two opposite things, so absence says which.
///
/// Residue applies only where a rule moves a *definition* (D7) -- a rule about a
/// shape has nothing to be incomplete about. Both cases emitted `residue: []`,
/// so a consumer could not tell "I looked and found nothing left" from "I never
/// made that claim": a count meaning *not run* reading exactly like a count
/// meaning *clean*, in the plane an agent acts on.
#[test]
fn residue_is_absent_when_the_question_does_not_apply() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(path.join("a.rb"), "def a\n  return nil\nend\n").expect("write");
    std::fs::write(
        path.join("b.rb"),
        "class Account\n  def display_name\n    @n\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(
        path.join("rename.yml"),
        "method: Account#display_name\nrename: full_name\n",
    )
    .expect("write");

    let report = |args: &[&str]| -> serde_json::Value {
        let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(args)
            .current_dir(path)
            .output()
            .expect("binary runs");
        serde_json::from_slice(&out.stdout).expect("json")
    };

    // A shape rule moves no name, so the question does not apply: absent.
    let shape = report(&["check", "style/return-nil", "a.rb", "-j"]);
    assert!(shape.get("residue").is_none(), "{shape}");

    // A rename that found nothing left over: present and empty, which is the
    // opposite meaning and now looks different.
    let rename = report(&["check", "rename.yml", "b.rb", "-j"]);
    assert_eq!(
        rename["residue"]
            .as_array()
            .expect("present when a name moved")
            .len(),
        0
    );
}

/// A fixture can pin what a rule *reports*, not only what it rewrites.
///
/// A rename's residue report is the product; a fixture that pinned the rewrite
/// and said nothing about the report covered the half that is easy to get right.
///
/// The evaluation checks every assertion a case makes rather than the first: as
/// an `else if` chain, a case carrying `output:` and `residue:` checked only
/// `output:`, so it looked like it asserted two things and asserted one.
#[test]
fn a_fixture_can_assert_what_was_left_unaccounted_for() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    let rule = "- id: t/def\n  \
        match: |\n    def display_name(*$P)\n      $B\n    end\n  \
        rewrite: |\n    def full_name(*$P)\n      $B\n    end\n  \
        tests:\n\
        \x20   - input: |\n        class Account\n          def display_name\n            @n\n          end\n\n          \
        def go\n            other.send(:display_name)\n          end\n        end\n      residue: {}\n\
        - id: t/calls\n  match: $R.display_name\n  rewrite: $R.full_name\n";

    let run = |body: &str| {
        std::fs::write(path.join("r.yml"), body).expect("write");
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(["test", "r.yml"])
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    // One reach the rename cannot convert: the symbol handed to `send`.
    assert_eq!(run(&rule.replace("{}", "1")).status.code(), Some(0));

    // And the assertion actually bites.
    let out = run(&rule.replace("{}", "3"));
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("unaccounted"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // `residue:` on a rule set that moves no name would pass at zero forever.
    std::fs::write(
        path.join("shape.yml"),
        "id: t/shape\nmatch: return nil\nrewrite: return\n\
         tests:\n\x20 - input: \"def a\\n  return nil\\nend\\n\"\n\x20   residue: 0\n",
    )
    .expect("write");
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["test", "shape.yml"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
}

/// A rule that does not load says why before `rwr test` says it has no
/// fixtures: the load error is the one to fix first.
#[test]
fn rwr_test_reports_a_load_error_before_missing_fixtures() {
    let dir = files(&[(
        "r.yml",
        "id: t/note\nmatch: foo($A)\nrewrite: \"bar($A) # note\"\n",
    )]);
    let out = rwr(&["test", &arg(&dir, "r.yml")]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("ends in a comment"),
        "{}",
        stderr(&out)
    );
    assert!(!stderr(&out).contains("no fixtures"), "{}", stderr(&out));
}

/// A directory holding a good file, a broken one, and a template, with a
/// rename rule for the same name -- the shape every "what did the run not
/// see" assertion below needs.
fn blind_spot_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("app.rb"),
        "class Account\n  def display_name\n    @n\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(
        path.join("broken.rb"),
        "class Broken\n  def display_name(\n    @n\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(path.join("page.haml"), "%p= account.display_name\n").expect("write");
    std::fs::write(
        path.join("rename.yml"),
        "method: Account#display_name\nrename: full_name\n",
    )
    .expect("write");
    dir
}

fn run_in(path: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(args)
        .current_dir(path)
        .output()
        .expect("binary runs")
}

/// `find` must say what it could not read, on both of its paths.
///
/// A file with a syntax error was dropped with no signal at all on the pattern
/// path, and named only in text on the designator path -- so `-j`, the flag the
/// skill tells every agent to always use, reported a clean search over a
/// repository it had not fully read.
#[test]
fn find_names_the_files_it_could_not_parse() {
    let dir = blind_spot_fixture();
    let path = dir.path();

    for arg in ["$R.display_name", "Account#display_name"] {
        let out = run_in(path, &["find", arg, ".", "-j"]);
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        let unparsed = doc["unparsed"].as_array().expect("always present");
        assert_eq!(unparsed.len(), 1, "{arg}: {doc}");
        assert!(
            unparsed[0]
                .as_str()
                .is_some_and(|f| f.ends_with("broken.rb")),
            "{arg}: {doc}"
        );

        // Text mode says the same thing, on stderr where warnings go.
        let out = run_in(path, &["find", arg, "."]);
        assert!(
            stderr(&out).contains("did not parse"),
            "{arg}: {}",
            stderr(&out)
        );
    }
}

/// `find -j` must carry the template account `check -j` carries.
///
/// The Haml hit was printed in text mode and dropped from the JSON, which is
/// worse than hiding it behind `--verbose`: the signal vanishes behind the flag
/// a machine consumer is told to pass.
#[test]
fn find_carries_the_template_account_into_json() {
    let dir = blind_spot_fixture();
    let path = dir.path();

    for arg in ["$R.display_name", "Account#display_name"] {
        let out = run_in(path, &["find", arg, ".", "-j"]);
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        assert_eq!(doc["templates_skipped"], 1, "{arg}: {doc}");
        let found = doc["template_residue"].as_array().expect("always present");
        assert_eq!(found.len(), 1, "{arg}: {doc}");
        assert!(
            found[0]["file"]
                .as_str()
                .is_some_and(|f| f.ends_with("page.haml")),
            "{arg}: {doc}"
        );
    }
}

/// A file rwr cannot open answered byte-for-byte as an empty directory does.
///
/// Exit 1, `matches: []`, `residue: []` -- the same answer for "there is
/// nothing here" and "I could not look", which is the blind spot the whole
/// residue contract exists to prevent.
#[cfg(unix)]
#[test]
fn an_unreadable_file_is_never_silent() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    let locked = path.join("app.rb");
    std::fs::write(
        &locked,
        "class Account\n  def display_name\n    @n\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(
        path.join("rename.yml"),
        "method: Account#display_name\nrename: full_name\n",
    )
    .expect("write");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    // Root reads anything, so there would be nothing to observe.
    if std::fs::read(&locked).is_ok() {
        return;
    }

    for args in [
        vec!["find", "$R.display_name", ".", "-j"],
        vec!["find", "Account#display_name", ".", "-j"],
        vec!["check", "rename.yml", ".", "-j"],
    ] {
        let out = run_in(path, &args);
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        let files = doc["unreadable"].as_array().expect("always present");
        assert_eq!(files.len(), 1, "{args:?}: {doc}");
        assert!(
            files[0].as_str().is_some_and(|f| f.ends_with("app.rb")),
            "{args:?}: {doc}"
        );
    }

    let out = run_in(path, &["find", "$R.display_name", "."]);
    assert!(
        stderr(&out).contains("could not be read"),
        "{}",
        stderr(&out)
    );
}

/// `--profile`'s `parsed` count is the surface an engineer reads to sanity-check
/// a run, and it counted the files that never parsed as parsed.
#[test]
fn profile_does_not_count_an_unparsed_file_as_parsed() {
    let dir = blind_spot_fixture();
    let out = run_in(dir.path(), &["find", "$R.display_name", ".", "--profile"]);
    let err = stderr(&out);
    let line = err
        .lines()
        .find(|l| l.contains("scan"))
        .unwrap_or_else(|| panic!("a scan line: {err}"));
    assert!(line.contains("1 parsed"), "app.rb only: {line}");
    assert!(line.contains("1 unparsed"), "broken.rb: {line}");
}

/// `-J` is `-j` on one line, for every verb.
///
/// `find -J` used to emit a bare row per match, with nowhere to put residue,
/// the files it could not read, or the reading it took of a designator -- so
/// the account of blind spots held or not depending on which flag was passed.
/// cli-conventions described a tagged event stream with a `finished`
/// terminator; nothing in the binary ever emitted one, and narrowing the
/// contract to one document per run is what D5 chose.
#[test]
fn ndjson_is_the_same_document_on_one_line() {
    let dir = blind_spot_fixture();
    let path = dir.path();

    for args in [
        vec!["find", "$R.display_name", "."],
        vec!["find", "Account#display_name", "."],
        vec!["check", "rename.yml", "."],
    ] {
        let mut stream = args.clone();
        stream.push("-J");
        let out = run_in(path, &stream);
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            text.trim().lines().count(),
            1,
            "{args:?}: one document per run: {text}"
        );
        let streamed: serde_json::Value = serde_json::from_str(text.trim()).expect("json");

        let mut document = args.clone();
        document.push("-j");
        let out = run_in(path, &document);
        let pretty: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        assert_eq!(streamed, pretty, "{args:?}: same document, different width");

        // The thing the row shape could not carry.
        assert!(streamed["unparsed"].is_array(), "{args:?}: {streamed}");
    }
}

/// A suppression naming a rule that does not exist must not be silent.
///
/// `docs/suppressing.md` promises in bold that silence is the one thing a
/// suppression can never do, and this was the hole: a real id on a non-firing
/// line reports stale, a bare directive reports malformed, and a typo'd id --
/// the likeliest of the three, since the docs' examples are pack-namespaced
/// while a standalone rule file's id is its bare stem -- reported nothing at
/// all while the finding stayed live.
#[test]
fn a_suppression_naming_no_known_rule_is_reported() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("no_puts.yml"),
        "match: puts($A)\ndescription: no puts in production code\n",
    )
    .expect("write");
    std::fs::write(
        path.join("app.rb"),
        "puts 1 # rwr:ignore style/no-puts\nputs 2 # rwr:ignore other/thing\n",
    )
    .expect("write");

    let out = run_in(path, &["check", "no_puts.yml", "app.rb", "-j"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    let unknown = doc["unknown_suppressions"]
        .as_array()
        .expect("always present");
    assert_eq!(unknown.len(), 2, "{doc}");

    // The typo carries the rule it meant; the other pack's id carries no guess.
    assert_eq!(unknown[0]["rule"], "style/no-puts", "{doc}");
    assert_eq!(unknown[0]["did_you_mean"], "no_puts", "{doc}");
    assert!(unknown[1]["did_you_mean"].is_null(), "{doc}");

    // Neither is claimed as stale: rwr never evaluated those rules, so it
    // established nothing about what they would have accepted.
    assert!(
        doc["stale_suppressions"]
            .as_array()
            .expect("present")
            .is_empty(),
        "{doc}"
    );

    // And the findings are still live -- the directives silenced nothing.
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));

    let out = run_in(path, &["check", "no_puts.yml", "app.rb"]);
    let err = stderr(&out);
    assert!(err.contains("does not have"), "{err}");
    assert!(err.contains("did you mean `no_puts`"), "{err}");
}

/// `find -j` carries the suppression audit it already printed in text.
///
/// The same drift as the template account: the four directive outcomes went to
/// stderr on every verb and only one of them reached `find`'s document, so an
/// agent searching with a designator was told a directive had silenced a site
/// but never that another directive named a rule nothing has.
#[test]
fn find_carries_the_suppression_audit_into_json() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    std::fs::write(
        path.join("app.rb"),
        "class Account\n  def display_name\n    @n\n  end\nend\n\
         \nAccount.new.display_name # rwr:ignore Account#display_name\n\
         Account.new.display_name # rwr:ignore acount/display-name\n",
    )
    .expect("write");

    let out = run_in(path, &["find", "Account#display_name", ".", "-j"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    for field in [
        "suppressed",
        "stale_suppressions",
        "unknown_suppressions",
        "malformed_directives",
    ] {
        assert!(doc[field].is_array(), "{field} always present: {doc}");
    }
    let unknown = doc["unknown_suppressions"].as_array().expect("present");
    assert_eq!(unknown.len(), 1, "{doc}");
    assert_eq!(unknown[0]["rule"], "acount/display-name", "{doc}");

    // A bare pattern names no rule, so it reads no directives -- the fields are
    // present and empty rather than missing.
    let out = run_in(path, &["find", "$R.display_name", ".", "-j"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert!(
        doc["unknown_suppressions"]
            .as_array()
            .expect("present")
            .is_empty(),
        "{doc}"
    );
}

/// A dispatcher in a file of its own is still reported.
///
/// `public_send("display_#{attr}")` contains no part of `display_name`, so the
/// prefilter's required literals cannot admit the file and its anchor cannot
/// either -- only the dispatcher can. The identical code in one file was
/// reported all along, which is why splitting it is the test worth having:
/// a decorator, a serializer or a form object beside the model it reaches is
/// ordinary app structure, not an edge case.
#[test]
fn a_dynamic_reach_is_reported_from_a_file_of_its_own() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        dir.path().join("account.rb"),
        "class Account\n  def display_name\n    \"x\"\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("dispatch.rb"),
        "class Account\n  def dynamic_call(attr)\n    public_send(\"display_#{attr}\")\n  end\nend\n",
    )
    .expect("write");

    let out = rwr(&[
        "find",
        "Account#display_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let account = stderr(&out);
    assert!(account.contains("could not account for"), "{account}");
    assert!(account.contains("dispatch.rb"), "{account}");
}

/// A rename written as a macro accounts for what it missed, like `def` does.
///
/// `attr_reader :display_name` -> `attr_reader :full_name` moves the definition
/// and breaks every caller, and it used to report `residue: []` and exit 0. The
/// same rename spelled as a `def` pattern named all of them, which is what makes
/// it a defect rather than a limit.
#[test]
fn a_macro_rename_accounts_for_what_it_missed() {
    let dir = fixture(concat!(
        "class Account\n",
        "  attr_reader :display_name\n",
        "end\n",
        "\n",
        "class Report\n",
        "  def render(account)\n",
        "    account.display_name\n",
        "  end\n",
        "end\n",
    ));
    let out = rwr(&[
        "check",
        "attr_reader :display_name",
        "-r",
        "attr_reader :full_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let account = stderr(&out);
    assert!(account.contains("could not account for"), "{account}");
    assert!(account.contains("account.display_name"), "{account}");
}

/// A macro inside `class << self` configures the **class** method, so an
/// instance rename must leave it alone and a class rename must reach it.
///
/// D94 gave the definition rules a singleton guard; D90's macro rules, added in
/// the same release, were left unconstrained, so `Account#display_name` renamed
/// `attr_accessor :display_name` in the singleton body -- a `NoMethodError` for
/// every caller of `Account.display_name`. The round-trip property test passes
/// byte-for-byte on that output, because the wrong rewrite is reversible.
#[test]
fn a_singleton_macro_belongs_to_the_class_method() {
    let dir = fixture(
        "class Account\n  def display_name\n    \"instance\"\n  end\n\n  class << self\n    \
         attr_accessor :display_name\n    define_method(:display_name) { \"class\" }\n    \
         private :display_name\n  end\nend\n",
    );
    let path = dir.path().to_str().expect("utf8");

    let instance = rwr(&["check", "Account#display_name", "-r", "full_name", path]);
    let text = String::from_utf8_lossy(&instance.stdout);
    assert!(
        text.contains("would rewrite 1 site"),
        "only the instance `def` is this method: {text}"
    );

    let class = rwr(&["check", "Account.display_name", "-r", "full_name", path]);
    let text = String::from_utf8_lossy(&class.stdout);
    assert!(
        text.contains("would rewrite 3 site"),
        "the three singleton macros are the class method's: {text}"
    );
}

/// A designator naming a method rwr has no rule set for is refused, not quietly
/// demoted to a pattern.
///
/// `#` opens a comment in Ruby, so as a pattern `Account#==` is the bare
/// constant `Account` -- a different question, answered at exit 0. `rewrite`
/// used to get further and fail `verify` with "unexpected constant path after
/// `class`", a true report of a symptom three steps from the cause (B1).
#[test]
fn an_operator_or_writer_designator_is_refused() {
    let source = "class Account\n  def ==(other)\n    true\n  end\n\n  def name=(v)\n    \
                  @name = v\n  end\nend\n";
    let dir = fixture(source);
    let path = dir.path().to_str().expect("utf8");

    for (arg, offender) in [("Account#==", "`==`"), ("Account#name=", "`name=`")] {
        for verb in ["check", "rewrite"] {
            let out = rwr(&[verb, arg, "-r", "renamed", path]);
            let text = stderr(&out);
            assert!(
                text.contains("cannot build a rename for") && text.contains(offender),
                "{verb} {arg}: {text}"
            );
            assert_ne!(out.status.code(), Some(0), "{verb} {arg}: {text}");
        }
    }
    // `find` never calls `load_all`, so it had its own way to the pattern path
    // and stayed silent at exit 0 long after the other two verbs refused.
    // One argument, one answer, one exit code, whichever verb reads it.
    for arg in ["Account#==", "Account#name="] {
        let out = rwr(&["find", arg, path]);
        let text = stderr(&out);
        assert_eq!(out.status.code(), Some(5), "find {arg}: {text}");
        assert!(
            text.contains("cannot build a rename for"),
            "find {arg}: {text}"
        );
    }

    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    assert_eq!(after, source, "a refusal writes nothing");
}

/// An unqualified designator reaches a namespaced class when the run can see
/// exactly one of that name (D100).
///
/// The hierarchy keyed classes by their last constant segment while scopes used
/// the qualified name, so `Account` and `Billing::Account` were the same class
/// to one half of the engine and different classes to the other. Three silent
/// answers came out of that, and they pull in opposite directions -- which is
/// why they are pinned together.
#[test]
fn an_unqualified_designator_resolves_against_the_classes_it_can_see() {
    let namespaced = "module Billing\n  class Account\n    def display_name\n      \"base\"\n    \
                      end\n  end\nend\n";

    // (a) The only class of that name is namespaced, so the short name reaches
    // it. This returned zero sites at exit 1, and did not appear in residue
    // either -- the same answer as "no such code exists".
    let dir = fixture(namespaced);
    let out = rwr(&[
        "find",
        "Account#display_name",
        dir.path().to_str().expect("utf8"),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "a namespaced class is reachable by its short name: {}",
        stderr(&out)
    );

    // (b) And its subclasses come with it. `subclasses: true` was inert for a
    // namespaced superclass: the override was neither rewritten nor reported.
    let dir = fixture(&format!(
        "{namespaced}\nclass Premium < Billing::Account\n  def display_name\n    \"override\"\n  \
         end\n\n  def label\n    display_name\n  end\nend\n"
    ));
    let out = rwr(&[
        "check",
        "Billing::Account#display_name",
        "-r",
        "full_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("would rewrite 3 site"),
        "the base, the override and its implicit call: {text}"
    );

    // (c) But two classes sharing a last segment are two classes. A top-level
    // rename reached `class Premium < Billing::Account`, which is not a
    // descendant of the class named.
    let dir = fixture(&format!(
        "class Account\n  def display_name\n    \"top\"\n  end\nend\n\n{namespaced}\n\
         class Premium < Billing::Account\n  def display_name\n    \"override\"\n  end\nend\n"
    ));
    let out = rwr(&[
        "check",
        "Account#display_name",
        "-r",
        "full_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("would rewrite 1 site"),
        "only the top-level Account is named: {text}"
    );
}

/// A qualified designator never answers about a sibling namespace.
///
/// D100's widening is stated for an *unqualified* name; the code applied it to
/// any name whose last segment had exactly one candidate. So a run that could
/// not see `Sales::Account` -- because the path scope excluded it, or because
/// its file did not parse -- read `Sales::Account#display_name` as
/// `Billing::Account#display_name` and rewrote the class the caller had
/// explicitly named around. Qualifying the name is the documented remedy for an
/// ambiguous short one, which makes this the worst place to widen.
#[test]
fn a_qualified_designator_does_not_retarget_to_a_sibling() {
    let sales = "module Sales\n  class Account\n    def display_name\n      \"s\"\n    end\n  \
                 end\nend\n";
    let billing = "module Billing\n  class Account\n    def display_name\n      \"b\"\n    end\n  \
                   end\nend\n";

    // (a) Path-scoped: the ordinary CI shape. The scope excludes the class
    // named, so the answer is "no sites", not "a different Account's site".
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::create_dir_all(dir.path().join("billing")).expect("mkdir");
    std::fs::create_dir_all(dir.path().join("sales")).expect("mkdir");
    std::fs::write(dir.path().join("sales/account.rb"), sales).expect("write");
    std::fs::write(dir.path().join("billing/account.rb"), billing).expect("write");
    let out = rwr(&[
        "check",
        "Sales::Account#display_name",
        "-r",
        "full_name",
        dir.path().join("billing").to_str().expect("utf8"),
    ]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        !text.contains("would rewrite"),
        "Billing::Account is not Sales::Account: {text}"
    );

    // (b) And the same redirect arrived through a file that did not parse --
    // the run reported the unreadable file and quietly renamed the other class
    // at exit 0, which is two lanes' work combining into a wrong rewrite.
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        dir.path().join("sales.rb"),
        "module Sales\n  class Account\n    def(\n",
    )
    .expect("write");
    std::fs::write(dir.path().join("billing.rb"), billing).expect("write");
    let out = rwr(&[
        "rewrite",
        "Sales::Account#display_name",
        "-r",
        "full_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let after = std::fs::read_to_string(dir.path().join("billing.rb")).expect("read back");
    assert_eq!(
        after,
        billing,
        "an unparsed target does not redirect the rename: {}",
        stderr(&out)
    );
}

/// A rename reaches the call sites of the class it named, and no namesake's.
///
/// The definition side obeyed D100 and the call side did not: `resolve_type`
/// returned the bare last segment for a constant path, and `same_class`
/// short-circuits on string equality, so the hierarchy never got a chance to
/// tell `Account` from `Billing::Account`. A rename of the top-level one
/// rewrote both classes' calls and only one class's definition -- a
/// `NoMethodError` shipped at exit 0 with an empty residue list.
#[test]
fn a_rename_does_not_merge_classes_sharing_a_last_segment() {
    let both = "class Account\n  def display_name\n    \"t\"\n  end\nend\n\n\
                module Billing\n  class Account\n    def display_name\n      \"b\"\n    end\n  \
                end\nend\n\n\
                Account.new.display_name\nBilling::Account.new.display_name\n";
    let dir = fixture(both);
    let out = rwr(&[
        "rewrite",
        "Account#display_name",
        "-r",
        "full_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read back");
    assert!(
        after.contains("Account.new.full_name\nBilling::Account.new.display_name"),
        "only the named class's call moves: {after} ({})",
        stderr(&out)
    );
    assert_eq!(
        after.matches("def full_name").count(),
        1,
        "and only its definition: {after}"
    );
}

/// An ambiguous short name reaches no class at all -- calls included.
///
/// With two namespaced Accounts and no top-level one, the definition side
/// resolves to none of them (D100) while the call side resolved to *all* of
/// them: both classes' call sites were rewritten to a method neither defined.
/// Strictly worse than the behaviour D100 set out to fix.
#[test]
fn an_ambiguous_short_name_rewrites_no_call_site() {
    let source = "module Billing\n  class Account\n    def self.display_name\n      \"b\"\n    \
                  end\n  end\nend\n\n\
                  module Sales\n  class Account\n    def self.display_name\n      \"s\"\n    \
                  end\n  end\nend\n\n\
                  Sales::Account.display_name\nBilling::Account.display_name\n";
    let dir = fixture(source);
    let out = rwr(&[
        "rewrite",
        "Account.display_name",
        "-r",
        "full_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read back");
    assert_eq!(
        after,
        source,
        "neither class is `Account`, so nothing moves: {}",
        stderr(&out)
    );
}

/// A receiver written without its namespace means what Ruby means by it.
///
/// D100's rule covers every constant *written in source*, and the bare-constant
/// receiver was the one place still reading it literally: `Account.new` inside
/// `module Billing` is `Billing::Account`, and rwr called it the top-level
/// `Account` in both directions -- rewriting the call under one designator and
/// filing it as residue under the other.
#[test]
fn a_bare_constant_receiver_resolves_lexically() {
    let source = "class Account\n  def display_name\n    \"top\"\n  end\nend\n\n\
                  module Billing\n  class Account\n    def display_name\n      \"b\"\n    end\n  \
                  end\n\n  class Invoice\n    def who\n      Account.new.display_name\n    \
                  end\n  end\nend\n";

    // (a) The top-level designator must not reach it.
    let dir = fixture(source);
    let out = rwr(&[
        "rewrite",
        "Account#display_name",
        "-r",
        "full_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read back");
    assert_eq!(
        after.matches("full_name").count(),
        1,
        "only the top-level definition moves: {after} ({})",
        stderr(&out)
    );

    // (b) And the namespaced one must, rather than filing it as residue.
    let dir = fixture(source);
    let out = rwr(&[
        "rewrite",
        "Billing::Account#display_name",
        "-r",
        "full_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read back");
    assert!(
        after.contains("Account.new.full_name"),
        "the call belongs to the class that encloses it: {after} ({})",
        stderr(&out)
    );
}

/// A mixin named by a relative constant path is the same mixin.
///
/// `include Helpers::Numeric` inside `module App` is `App::Helpers::Numeric`,
/// exactly as the absolute spelling is, so the concern's `def` and the
/// implicit-self calls in its body belong to the class either way. Written
/// relatively they were dropped with nothing said -- and on rails that is
/// `ActiveModel::Type::Helpers::Numeric`, an override on three numeric types.
///
/// The concern's `def` is now moved rather than merely reported, which is what
/// the rename needs: the module overrides the parent for the class that includes
/// it, so leaving it behind sends every rewritten call site to the parent's
/// implementation instead -- a live program with different behaviour, and no
/// exception to notice. What this pins either way is that the two spellings
/// answer identically.
#[test]
fn a_relative_mixin_path_keeps_its_blind_spot_report() {
    for spelling in ["App::Helpers::Numeric", "Helpers::Numeric"] {
        let dir = fixture(&format!(
            "module App\n  module Helpers\n    module Numeric\n      def cast(v)\n        \
             v\n      end\n    end\n  end\n\n  class Value\n    def cast(v)\n      v\n    \
             end\n  end\n\n  class Integer < Value\n    include {spelling}\n  end\nend\n"
        ));
        let out = rwr(&[
            "check",
            "App::Value#cast",
            "-r",
            "zz",
            dir.path().to_str().expect("utf8"),
        ]);
        let text = stderr(&out);
        assert!(
            !text.contains("definition"),
            "`include {spelling}` must move the concern's def, not report it: {text}"
        );
        // Both the module's own `def` and the class's, so the two spellings
        // cannot differ by quietly reaching fewer sites. The count is on stdout.
        let counted = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            counted.contains("would rewrite 2 site(s)"),
            "`include {spelling}` reaches both definitions: {counted}"
        );
    }
}

/// A rename reaches a call however its arguments are written, or not written.
///
/// The call rules were `$R.{name}` and a bare `{name}`, which are the
/// *no-argument* shapes, so every call that passed one was left behind and
/// filed as residue. Loud, but for a method with a required argument that is
/// every call site there is: the definition moves and the file stops running.
/// Roughly a quarter of explicit-receiver calls in rails, discourse and
/// mastodon carry a parenthesised argument list.
///
/// The output is compared byte for byte, because the obvious fix is not enough
/// on its own: a template of `$R.{new}(*$A)` renders `w.caption()` on a call
/// that had no parentheses, which is a diff rwr has no business making.
#[test]
fn a_rename_reaches_a_call_that_passes_arguments() {
    let source = "class Widget\n  def label(suffix = nil)\n    \"w\"\n  end\n\n  \
                  def both\n    label\n    label(\"y\")\n    label \"z\"\n    self.label\n    \
                  self.label(\"q\")\n  end\nend\n\n\
                  w = Widget.new\nw.label\nw.label(\"y\")\nw.label \"z\"\n\
                  w.send(:label)\nw.send(:label, \"y\")\n";
    let dir = fixture(source);
    let out = rwr(&[
        "rewrite",
        "Widget#label",
        "-r",
        "caption",
        dir.path().to_str().expect("utf8"),
    ]);
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read back");
    assert_eq!(
        after,
        source.replace("label", "caption"),
        "every spelling moves, and only the name: {}",
        stderr(&out)
    );
    assert_eq!(out.status.code(), Some(0), "nothing left over: {after}");
}

/// A namespaced class-method designator runs, in every verb.
///
/// `expand`'s third definition spelling was `def {class}.{name}(*$P)`, which
/// for a constant path is `def Foo::Bar.connection` -- a **syntax error**;
/// Ruby's singleton receiver is a variable reference, and a path has to be
/// parenthesised. So all three verbs died at exit 3 with "pattern is not valid
/// Ruby", after announcing the correct reading, about an interpretation rwr
/// had already rejected -- the misdirection D99 set out to remove.
///
/// It pairs with the instance form: D100's remedy for an ambiguous short name
/// is "qualify it", and for a class method qualifying it refused to run.
#[test]
fn a_namespaced_class_method_designator_runs() {
    let source = "module Foo\n  class Bar\n    def self.connection\n      1\n    end\n  \
                  end\nend\n\nFoo::Bar.connection\n";
    let dir = fixture(source);
    let path = dir.path().to_str().expect("utf8");

    for args in [
        vec!["find", "Foo::Bar.connection", path],
        vec!["check", "Foo::Bar.connection", "-r", "link", path],
        vec!["rewrite", "Foo::Bar.connection", "-r", "link", "-d", path],
    ] {
        let out = rwr(&args);
        let said = stderr(&out);
        assert_ne!(out.status.code(), Some(3), "{args:?}: {}", said.trim());
        assert!(!said.contains("not valid Ruby"), "{args:?}: {said}");
    }
    // And it answers about the class, rather than merely surviving.
    let out = rwr(&["find", "Foo::Bar.connection", path]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("def self.connection") && text.contains("Foo::Bar.connection"),
        "the definition and the call: {text}"
    );

    let out = rwr(&["rewrite", "Foo::Bar.connection", "-r", "link", path]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read back");
    assert_eq!(after, source.replace("connection", "link"), "{after}");
}

/// And the spelling that names a namespaced class outright still reaches it.
///
/// `def (Foo::Bar).connection` is how Ruby writes the receiver this rule is
/// for when the receiver is a path -- rare (zero occurrences across rails,
/// discourse and mastodon) but legal, and dropping the rule rather than fixing
/// its spelling would have quietly given up a reach.
#[test]
fn a_parenthesised_singleton_def_is_reached() {
    let source = "module Foo\n  class Bar\n  end\nend\n\ndef (Foo::Bar).connection\n  1\nend\n";
    let dir = fixture(source);
    let out = rwr(&[
        "rewrite",
        "Foo::Bar.connection",
        "-r",
        "link",
        dir.path().to_str().expect("utf8"),
    ]);
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read back");
    assert!(
        after.contains("def (Foo::Bar).link"),
        "{after} ({})",
        stderr(&out)
    );
}

/// Template residue is deduplicated even when a name occurs twice on one line.
///
/// `dedup_by_key` drops only *adjacent* duplicates, so the sort key has to be
/// the dedup key. Sorting on `(file, line)` while deduping on
/// `(file, line, col)` let the per-sub-rule copies interleave: one occurrence
/// per line collapsed correctly and two survived seven times over. The
/// designator's sub-rule count is what multiplies it, so this got worse the
/// moment the call rules grew an argument list (D101).
#[test]
fn a_name_twice_on_one_template_line_is_reported_once_per_site() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        dir.path().join("widget.rb"),
        "class Widget\n  def key(x); x; end\nend\n",
    )
    .expect("write");
    std::fs::write(dir.path().join("p.html.haml"), "-# p\n= key + key\n").expect("write");

    let out = rwr(&[
        "check",
        "Widget#key",
        "-r",
        "feed_key",
        dir.path().to_str().expect("utf8"),
        "-j",
    ]);
    let doc: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("json document on stdout");
    let entries = doc["template_residue"]
        .as_array()
        .expect("template_residue");

    let distinct: std::collections::HashSet<_> = entries
        .iter()
        .map(|e| (e["file"].to_string(), e["line"].clone(), e["col"].clone()))
        .collect();
    assert_eq!(
        entries.len(),
        distinct.len(),
        "one entry per site, not one per sub-rule: {entries:#?}"
    );
    assert_eq!(distinct.len(), 2, "both occurrences reported: {entries:#?}");
}

/// The triage footer names a definition it could not move.
///
/// `degradation` counted only calls and symbols, so a truncated report told you
/// to start with symbols while a `definition` -- the one context meaning the
/// rewrite just applied does not hold together -- went unnamed, and could fall
/// inside the "and N more".
#[test]
fn the_triage_footer_names_a_definition_left_behind() {
    let dir = tempfile::tempdir().expect("temp dir");
    // `Widget` shares the concern, which is what keeps its `def` out of the
    // rename's reach: moving it would rename Widget's method too, and Widget's
    // call sites are outside the receiver narrowing. So it is a definition rwr
    // saw and declined -- exactly the context the footer has to name.
    std::fs::write(
        dir.path().join("main.rb"),
        "module Naming\n  def display_name; \"concern\"; end\nend\n\n\
         class Account\n  include Naming\n  def display_name; \"x\"; end\n\
           \x20 def dyn(f); public_send(\"display_#{f}\"); end\nend\n\n\
         class Widget\n  include Naming\nend\n",
    )
    .expect("write");
    let mut calls = String::from("class Caller\n  def run\n");
    for i in 0..50 {
        calls.push_str(&format!("    o{i}.display_name\n"));
    }
    calls.push_str("  end\nend\n");
    std::fs::write(dir.path().join("calls.rb"), calls).expect("write");

    let out = rwr(&[
        "check",
        "Account#display_name",
        "-r",
        "full_name",
        dir.path().to_str().expect("utf8"),
    ]);
    let text = stderr(&out);
    assert!(text.contains("too common here"), "footer expected: {text}");
    assert!(
        text.contains("1 definition(s)"),
        "the definition must be named, not left in `and N more`: {text}"
    );
}

/// The scope unit is what a rewrite *writes*, not what it matched (D105).
///
/// A rename's matched node is the whole `def ... end`, so scoping on the match
/// span let an edit anywhere in a body drag the signature in -- a line the
/// scope never named, rewritten with nothing said. That defeats the documented
/// CI story by construction.
#[test]
fn a_scoped_rename_does_not_reach_a_signature_the_scope_never_named() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    let mut body = String::from("class Widget\n  def display_name\n");
    for i in 1..=10 {
        body.push_str(&format!("    j = {i}\n"));
    }
    body.push_str("    \"w\"\n  end\nend\n");
    std::fs::write(path.join("widget.rb"), &body).expect("write");
    let rule = path.join("rename.yml");
    std::fs::write(&rule, "method: Widget#display_name\nrename: full_name\n").expect("write");

    // Line 12 is `j = 10`, ten lines below the signature on line 2.
    let run = |verb: &str| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args([verb, rule.to_str().unwrap(), "widget.rb:12"])
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    let checked = run("check");
    assert_eq!(
        checked.status.code(),
        Some(0),
        "the signature is not in scope: {}",
        String::from_utf8_lossy(&checked.stdout)
    );

    let rewritten = run("rewrite");
    let after = std::fs::read_to_string(path.join("widget.rb")).expect("read");
    assert_eq!(after, body, "the file must be untouched: {after}");
    assert_eq!(
        rewritten.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&rewritten.stdout)
    );

    // The signature's own line is still in scope when the scope names it.
    let named = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", rule.to_str().unwrap(), "widget.rb:2"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    let after = std::fs::read_to_string(path.join("widget.rb")).expect("read");
    assert!(
        after.contains("def full_name"),
        "{} / {after}",
        String::from_utf8_lossy(&named.stdout)
    );
}

/// The same thing through `--diff`, which is the spelling CI runs.
///
/// The `:N` form and a git hunk build the same scope, but only this path is the
/// documented promise -- "a rule with two thousand pre-existing sites does not
/// fail a pull request that added three" -- and it is the one that shipped
/// broken. A pattern rule whose match span is its edit span could not catch it.
#[test]
fn a_body_edit_does_not_put_its_signature_in_the_diff_scope() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    let mut before = String::from("class Widget\n  def display_name\n");
    for i in 1..=10 {
        before.push_str(&format!("    j = {i}\n"));
    }
    before.push_str("    \"w\"\n  end\nend\n");
    std::fs::write(path.join("widget.rb"), &before).expect("write");
    std::fs::write(
        path.join("rename.yml"),
        "method: Widget#display_name\nrename: full_name\n",
    )
    .expect("write");
    git(path, &["init", "-q", "--initial-branch=main", "."]);
    git(path, &["config", "user.email", "t@e.st"]);
    git(path, &["config", "user.name", "t"]);
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "base"]);

    // The whole change: line 12, ten lines below the signature.
    let after = before.replace("j = 10\n", "j = 99\n");
    std::fs::write(path.join("widget.rb"), &after).expect("write");

    let run = |verb: &str| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args([verb, "rename.yml", ".", "--diff"])
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    let checked = run("check");
    assert_eq!(
        checked.status.code(),
        Some(0),
        "nothing to do: {}",
        String::from_utf8_lossy(&checked.stdout)
    );
    run("rewrite");
    assert_eq!(
        std::fs::read_to_string(path.join("widget.rb")).expect("read"),
        after,
        "the signature was never in the change"
    );
}

/// Edit-range scoping must not become containment: you cannot rewrite half an
/// expression, so a multi-line atomic site named anywhere it writes is in scope.
#[test]
fn a_multi_line_site_is_in_scope_from_any_line_it_writes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    let source = "x = 1\nresult = things\n  .select { |t| t.active? }\n  .first\ny = 2\n";
    let run = |arg: &str| {
        std::fs::write(path.join("app.rb"), source).expect("write");
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args([
                "rewrite",
                "$R.select { |$X| $B }.first",
                "-r",
                "$R.find { |$X| $B }",
                arg,
            ])
            .current_dir(path)
            .output()
            .expect("binary runs");
        std::fs::read_to_string(path.join("app.rb")).expect("read")
    };

    // Line 3 holds the `.select`, line 4 the `.first`: both are written.
    for named in ["app.rb:3", "app.rb:4"] {
        let after = run(named);
        assert!(after.contains(".find {"), "{named} is in scope: {after}");
    }
    // Line 5 sits below the whole expression, which writes nothing there.
    let after = run("app.rb:5");
    assert_eq!(after, source, "nothing outside the site: {after}");
    // Line 2 holds the receiver, which a minimal diff leaves alone: the site's
    // bytes were already there, so a change to line 2 did not introduce it.
    let after = run("app.rb:2");
    assert_eq!(after, source, "no bytes written on line 2: {after}");
}

/// A scoped run that writes past its scope says so, on stderr and in `-j`.
///
/// The write is correct -- a site is rewritten whole or not at all -- and the
/// account of what rwr did beyond what was asked is the product, so it is
/// neither behind `-e` nor left for the reader to spot in the diff.
#[test]
fn writing_past_the_scope_is_reported() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    let source = "result = things\n  .select { |t| t.active? }\n  .first\n";
    let run = |args: &[&str]| {
        std::fs::write(path.join("app.rb"), source).expect("write");
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(args)
            .current_dir(path)
            .output()
            .expect("binary runs")
    };
    let rule = ["$R.select { |$X| $B }.first", "-r", "$R.find { |$X| $B }"];

    // Naming line 2 rewrites line 3 as well; nothing else can be done.
    let out = run(&[&["rewrite"], &rule[..], &["app.rb:2"]].concat());
    assert!(
        stderr(&out).contains("app.rb:2-3"),
        "the lines it wrote past the scope: {}",
        stderr(&out)
    );

    let json = run(&[&["rewrite"], &rule[..], &["app.rb:2", "-j"]].concat());
    let text = String::from_utf8_lossy(&json.stdout);
    assert!(text.contains("wrote_beyond_scope"), "{text}");

    // Naming both lines asks for exactly what gets written, so there is
    // nothing to disclose.
    let held = run(&[&["rewrite"], &rule[..], &["app.rb:2-3"]].concat());
    assert!(
        !stderr(&held).contains("did not name"),
        "nothing widened: {}",
        stderr(&held)
    );
    let json = run(&[&["rewrite"], &rule[..], &["app.rb:2-3", "-j"]].concat());
    assert!(
        !String::from_utf8_lossy(&json.stdout).contains("wrote_beyond_scope"),
        "{}",
        String::from_utf8_lossy(&json.stdout)
    );
}

/// A line past the end of the file is a mistake, not a clean "no match".
///
/// `0` and `10-5` both refuse and say why; `999` on a five-line file scoped the
/// run to nothing and exited 1, which reads as "searched, found none".
#[test]
fn a_line_past_the_end_of_the_file_is_refused() {
    let dir = fixture("def one\n  return nil\nend\n");
    let run = |arg: &str| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(["find", "return nil", arg])
            .current_dir(dir.path())
            .output()
            .expect("binary runs")
    };

    let past = run("fixture.rb:999");
    assert_eq!(past.status.code(), Some(2), "{}", stderr(&past));
    assert!(stderr(&past).contains("past its end"), "{}", stderr(&past));

    // The last line is still a line, newline or not.
    assert_eq!(run("fixture.rb:3").status.code(), Some(1));
    let no_newline = fixture("x = 1\ny = 2");
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["find", "y = 2", "fixture.rb:2"])
        .current_dir(no_newline.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

/// A rename that moved call sites and no definition may not exit 0.
///
/// The edit is real, so it is written -- but the rename is half applied and a
/// script read success. Two roads that survive the empty-body fix: the
/// definition sitting outside the walked path, which reports no residue at all
/// and was therefore *silent*; and a method defined by `attr_accessor`, where
/// the macro moves and the writer `label=` is left behind (D122).
#[test]
fn a_rename_that_moves_no_definition_does_not_exit_zero() {
    // The definition is outside the path the rewrite walks.
    let outside = tempfile::tempdir().expect("temp dir");
    let path = outside.path();
    std::fs::create_dir(path.join("lib")).expect("mkdir");
    std::fs::create_dir(path.join("app")).expect("mkdir");
    std::fs::write(
        path.join("lib/widget.rb"),
        "class Widget\n  def label\n    \"x\"\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(path.join("app/use.rb"), "p Widget.new.label\n").expect("write");
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Widget#label", "-r", "caption", "app"])
        .current_dir(path)
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    // The edit is real and stays written: this is a report, not a refusal.
    assert!(
        std::fs::read_to_string(path.join("app/use.rb"))
            .expect("read")
            .contains("caption"),
        "the edit it made is real"
    );
    assert!(stderr(&out).contains("half applied"), "{}", stderr(&out));

    // Widening the path finds the definition, so the rename completes cleanly.
    let whole = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Widget#label", "-r", "caption", "."])
        .current_dir(path)
        .output()
        .expect("binary runs");
    assert_eq!(whole.status.code(), Some(0), "{}", stderr(&whole));

    // An `attr_accessor` has no `def`, but moving its symbol *is* moving a
    // definition -- of the reader and the writer both -- so the guard must not
    // fire. Keyed on the literal call name it saw `$MACRO`, concluded no
    // definition moves, and warned "half applied" over a complete rename.
    let attr = fixture("class Widget\n  attr_accessor :label\nend\np Widget.new.label\n");
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Widget#label", "-r", "caption", "fixture.rb"])
        .current_dir(attr.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    // It still fires where the macro really is out of reach, which is the
    // population D122 exists for.
    let split = tempfile::tempdir().expect("temp dir");
    std::fs::create_dir_all(split.path().join("app")).expect("mkdir");
    std::fs::write(
        split.path().join("lib.rb"),
        "class Widget\n  attr_accessor :label\nend\n",
    )
    .expect("write");
    std::fs::write(split.path().join("app/use.rb"), "p Widget.new.label\n").expect("write");
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Widget#label", "-r", "caption", "app"])
        .current_dir(split.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("half applied"), "{}", stderr(&out));
}

/// An ordinary rename that does move its definition still exits 0.
///
/// The guard above must not fire on the flagship case, nor on a same-named
/// method of the *other* kind: `def self.label` beside `def label` is a
/// different method, declining it is correct, and it is reported as definition
/// residue -- which is why the exit code keys on what moved rather than on the
/// residue report.
#[test]
fn a_complete_rename_still_exits_zero() {
    for (what, source) in [
        (
            "the ordinary case",
            "class Widget\n  def label\n    \"x\"\n  end\nend\np Widget.new.label\n",
        ),
        (
            "beside a class method of the same name",
            "class Widget\n  def self.label\n    \"c\"\n  end\n\n  def label\n    \"i\"\n  end\nend\np Widget.new.label\n",
        ),
    ] {
        let dir = fixture(source);
        let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(["rewrite", "Widget#label", "-r", "caption", "fixture.rb"])
            .current_dir(dir.path())
            .output()
            .expect("binary runs");
        assert_eq!(out.status.code(), Some(0), "{what}: {}", stderr(&out));
        assert!(
            !stderr(&out).contains("half applied"),
            "{what}: {}",
            stderr(&out)
        );
    }
}

/// A collision refusal may not write the rest of the rename.
///
/// The collision guard itself is right -- the method's own parameter really is
/// named `color`, so renaming `tint` to `color` there would shadow it. But the
/// refusal was a per-file `ScanOutcome::Refused`: it declined the definition's
/// file and wrote every other file anyway, so both call sites moved, the
/// definition kept its name, and the tree raised `NoMethodError` at exit 5.
/// D110's shape arriving by a different road (D120).
#[test]
fn a_collision_refusal_does_not_write_the_rest_of_the_rename() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    let def =
        "class Widget\n  def tint(text, color, mode: nil)\n    [text, color, mode]\n  end\nend\n";
    let call = "w = Widget.new\nw.tint('a', 'b')\nWidget.new.tint('c', 'd')\n";
    // Named so the walk reaches the call site before the refusal.
    std::fs::write(path.join("a_call.rb"), call).expect("write");
    std::fs::write(path.join("z_def.rb"), def).expect("write");

    let run = |verb: &str| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args([verb, "Widget#tint", "-r", "color", "."])
            .current_dir(path)
            .output()
            .expect("binary runs")
    };

    let out = run("rewrite");
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(path.join("a_call.rb")).expect("read"),
        call,
        "a refusal writes nothing"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("z_def.rb")).expect("read"),
        def,
        "a refusal writes nothing"
    );
    // It still says which file and why, because that is the way forward.
    assert!(
        stderr(&out).contains("already a local variable"),
        "{}",
        stderr(&out)
    );

    // D29: the preview must not disagree with the apply.
    assert_eq!(
        run("check").status.code(),
        out.status.code(),
        "the preview must not disagree with the apply"
    );
}

/// The guard is about renames, not about collisions. A rule that moves no
/// definition has independent sites, so declining one file leaves the rest
/// correct -- and those other files must still be written.
#[test]
fn a_collision_on_a_rule_that_moves_no_definition_declines_only_that_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path();
    // `detect` is already a local here, so rewriting `select { }.first` into
    // `detect { }` in this file would collide with it.
    let clash = "detect = 1\nxs.select { |x| x.ok? }.first\n";
    std::fs::write(path.join("a_clash.rb"), clash).expect("write");
    std::fs::write(path.join("z_clean.rb"), "ys.select { |y| y.ok? }.first\n").expect("write");

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "performance/detect", "--unsafe", "."])
        .current_dir(path)
        .output()
        .expect("binary runs");

    assert_eq!(
        std::fs::read_to_string(path.join("a_clash.rb")).expect("read"),
        clash,
        "the colliding file is declined"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("z_clean.rb")).expect("read"),
        "ys.detect { |y| y.ok? }\n",
        "an independent site still rewrites"
    );
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
}

/// A rename must reach a method whose body is empty.
///
/// Prism gives `def label; end` a nil body, so the definition rule's `$B` had
/// nothing to bind and the pattern did not match. The call sites moved, the
/// definition kept its name, and the run exited 0 -- a half-applied rename
/// reported as success. The parameter list is irrelevant; the empty body is
/// the whole trigger (D121).
#[test]
fn a_rename_reaches_a_method_with_an_empty_body() {
    for (what, source, want) in [
        (
            "one line, no parameters",
            "class Widget\n  def label; end\n  def run; label; end\nend\n",
            "class Widget\n  def caption; end\n  def run; caption; end\nend\n",
        ),
        (
            "one line, with parameters",
            "class Widget\n  def label(a); end\n  def run; label(1); end\nend\n",
            "class Widget\n  def caption(a); end\n  def run; caption(1); end\nend\n",
        ),
        (
            "two lines",
            "class Widget\n  def label\n  end\n\n  def run; label; end\nend\n",
            "class Widget\n  def caption\n  end\n\n  def run; caption; end\nend\n",
        ),
        (
            "a class method",
            "class Widget\n  def self.label; end\n  def run; Widget.label; end\nend\n",
            "class Widget\n  def self.caption; end\n  def run; Widget.caption; end\nend\n",
        ),
    ] {
        let designator = if what == "a class method" {
            "Widget.label"
        } else {
            "Widget#label"
        };
        let dir = fixture(source);
        let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(["rewrite", designator, "-r", "caption", "fixture.rb"])
            .current_dir(dir.path())
            .output()
            .expect("binary runs");
        // Minimal diff: only the name moves, and the empty body keeps its shape.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read"),
            want,
            "{what}: {}",
            stderr(&out)
        );
        assert_eq!(out.status.code(), Some(0), "{what}: {}", stderr(&out));
        assert!(
            !stderr(&out).contains("definition"),
            "{what}: no definition left behind: {}",
            stderr(&out)
        );
    }
}

/// A concern's `def` is the including class's own method, and a rename moves it.
///
/// The two halves of the engine disagreed: `residue` consults
/// `hierarchy.contributes_to` and the matcher did not, so a rename rewrote every
/// call site, declined the very definition the same run *reported*, and exited 1
/// saying so. Self-contradictory output over a tree that no longer ran. 85 files
/// in mastodon and 208 in rails say `extend ActiveSupport::Concern`, so every
/// rename of a concern-defined method had half-applied in every release to date.
#[test]
fn a_rename_reaches_a_definition_a_concern_contributes() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        dir.path().join("concern.rb"),
        "module Suspensions\n  extend ActiveSupport::Concern\n  def suspended?\n    \
         true\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("account.rb"),
        "class Account\n  include Suspensions\nend\n",
    )
    .expect("write");
    std::fs::write(dir.path().join("use.rb"), "p Account.new.suspended?\n").expect("write");

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Account#suspended?", "-r", "blocked?", "."])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        std::fs::read_to_string(dir.path().join("concern.rb"))
            .expect("read")
            .contains("def blocked?"),
        "the concern's definition moves: {}",
        stderr(&out)
    );
    assert!(
        std::fs::read_to_string(dir.path().join("use.rb"))
            .expect("read")
            .contains("blocked?"),
        "and so does the call site"
    );
    // A plain module is the same mechanism, so `extend ActiveSupport::Concern`
    // must not be what the reach depends on.
    let plain = fixture(
        "module Plain\n  def tally\n    1\n  end\nend\nclass Account\n  include Plain\n\
         end\np Account.new.tally\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Account#tally", "-r", "count", "fixture.rb"])
        .current_dir(plain.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        !std::fs::read_to_string(plain.path().join("fixture.rb"))
            .expect("read")
            .contains("tally"),
        "no occurrence of the old name survives: {}",
        stderr(&out)
    );
}

/// A concern shared with a class outside the anchor's hierarchy is declined.
///
/// Renaming it would rename that class's method too -- correct Ruby, and a wider
/// question than the designator asked. Worse, the sibling's call sites sit
/// outside the receiver narrowing, so they would *not* move with it: the rename
/// would complete, exit 0, and leave a break nothing reports. Declining keeps
/// the definition in the account and the exit code non-zero.
#[test]
fn a_concern_shared_outside_the_hierarchy_is_not_renamed() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(
        dir.path().join("concern.rb"),
        "module Suspensions\n  def suspended?\n    true\n  end\nend\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("models.rb"),
        "class Account\n  include Suspensions\nend\n",
    )
    .expect("write");
    // The other includer sits in a file of its own that names *nothing* in
    // Account's tree, so the hierarchy reaches it only by growing its search set
    // through the module (D124). Written beside Account it would be parsed
    // either way, and the exclusivity check would pass vacuously -- the test
    // would hold with the mixin link reverted, which is no guard at all.
    std::fs::write(
        dir.path().join("invoice.rb"),
        "class Invoice\n  include Suspensions\nend\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("use.rb"),
        "p Account.new.suspended?\np Invoice.new.suspended?\n",
    )
    .expect("write");

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Account#suspended?", "-r", "blocked?", "."])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    assert!(
        std::fs::read_to_string(dir.path().join("concern.rb"))
            .expect("read")
            .contains("def suspended?"),
        "the shared definition stays put"
    );
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("half applied"), "{}", stderr(&out));
    // A subclass of the anchor sharing the concern is not an outsider, so that
    // rename still completes.
    let sub = fixture(
        "module Suspensions\n  def suspended?\n    true\n  end\nend\nclass Account\n  \
         include Suspensions\nend\nclass Premium < Account\n  include Suspensions\nend\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args([
            "rewrite",
            "Account#suspended?",
            "-r",
            "blocked?",
            "fixture.rb",
        ])
        .current_dir(sub.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

/// `extend M` puts M's `def` on the *singleton* table, so a `#` rename must not
/// move it.
///
/// The mixin map lumps `include`, `prepend` and `extend` together, which is
/// right for a report -- any of them could be where the method is written -- and
/// wrong for a rewrite. Asked undifferentiated, an instance rename would have
/// claimed a class method's definition: a wrong rewrite from a node identical to
/// the one it wanted.
#[test]
fn an_extended_module_is_not_an_instance_methods_definition() {
    let dir = fixture(
        "module Finders\n  def find_it\n    1\n  end\nend\nclass Account\n  extend Finders\n\
         end\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Account#find_it", "-r", "locate", "fixture.rb"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    assert!(
        std::fs::read_to_string(dir.path().join("fixture.rb"))
            .expect("read")
            .contains("def find_it"),
        "an extended module's def is not the instance method: {}",
        stderr(&out)
    );
}

/// An `attr_accessor` rename carries the writer call sites.
///
/// One macro defines `label` and `label=`, so moving its symbol renames both --
/// and `$R.label(*$A)` cannot reach `w.label = 1`, whose method name is
/// `label=`. rwr reported "2 site(s)" over a tree that raised
/// `undefined method 'label='`. D99 refuses `Widget#label=` as a designator, so
/// there is no second command to send the caller to either.
#[test]
fn an_attr_accessor_rename_carries_the_writer() {
    let dir = fixture(
        "class Widget\n  attr_accessor :label\nend\nw = Widget.new\nw.label = 1\np w.label\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Widget#label", "-r", "caption", "fixture.rb"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    assert!(
        !after.contains("label"),
        "nothing of the old name survives: {after}"
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

/// A hand-written `def name=` is a separate method, and the rename leaves it.
///
/// The macro is the only thing that distinguishes the two cases: `attr_accessor`
/// renames reader and writer in one edit, while `def label` and `def label=` are
/// two methods and a caller renaming one may mean nothing by the other. Moving
/// the writer call sites here would break a rename that is correct today.
#[test]
fn a_hand_written_writer_is_left_alone() {
    let source = "class Widget\n  def label\n    @label\n  end\n\n  def label=(v)\n    \
                  @label = v\n  end\nend\nw = Widget.new\nw.label = 1\np w.label\n";
    let dir = fixture(source);
    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Widget#label", "-r", "caption", "fixture.rb"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    assert!(after.contains("def label=(v)"), "the writer stays: {after}");
    assert!(
        after.contains("w.label = 1"),
        "and so do its callers: {after}"
    );
    assert!(after.contains("def caption"), "the reader moves: {after}");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    // And the writer it declined is not filed as residue: `label=` is a
    // different identifier from the one the run is about, and reporting it made
    // a correct, complete rename look incomplete.
    assert!(
        !stderr(&out).contains("could not account for"),
        "nothing to report here: {}",
        stderr(&out)
    );
}

/// Runs a designator rename in `dir`, once as text and once as `-j`, from the
/// same tree: `check` writes nothing, so both planes see the same input.
fn rename_both_planes(dir: &std::path::Path, args: &[&str]) -> (Output, serde_json::Value) {
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args(args)
            .args(extra)
            .current_dir(dir)
            .output()
            .expect("binary runs")
    };
    let doc = json(&run(&["-j"]));
    (run(&[]), doc)
}

/// An operator assignment on `self` reads and writes the accessor in one
/// message, so an `attr_accessor` rename carries it (D125).
#[test]
fn an_attr_accessor_rename_carries_self_operator_assignments() {
    let dir = fixture(
        "class Widget\n  attr_accessor :size\n\n  def grow\n    self.size += 1\n    \
         self.size -= 2\n    self.size &&= 3\n  end\nend\n",
    );
    let args = ["check", "Widget#size", "-r", "dimension", "fixture.rb"];
    let (text, doc) = rename_both_planes(dir.path(), &args);
    assert_eq!(text.status.code(), Some(1), "{}", stderr(&text));
    assert_eq!(doc["changed"][0]["sites"], 4, "{doc}");
    assert!(
        String::from_utf8_lossy(&text.stdout).contains("4 site(s)"),
        "{}",
        String::from_utf8_lossy(&text.stdout)
    );

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Widget#size", "-r", "dimension", "fixture.rb"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    assert!(
        !after.contains("size"),
        "nothing of the old name survives: {after}"
    );
    assert!(after.contains("self.dimension += 1"), "{after}");
}

/// A receiver a Sorbet signature types is resolved for an operator assignment
/// as it is for a plain call.
#[test]
fn an_attr_accessor_rename_carries_a_typed_or_assignment() {
    let dir = fixture(
        "# typed: true\nclass Widget\n  attr_accessor :size\nend\n\nclass Shop\n  \
         extend T::Sig\n\n  sig { params(widget: Widget).void }\n  def stock(widget)\n    \
         widget.size ||= 1\n  end\nend\n",
    );
    let args = ["check", "Widget#size", "-r", "dimension", "fixture.rb"];
    let (text, doc) = rename_both_planes(dir.path(), &args);
    assert_eq!(text.status.code(), Some(1), "{}", stderr(&text));
    assert_eq!(doc["changed"][0]["sites"], 2, "{doc}");
    assert_eq!(doc["residue"], serde_json::json!([]), "{doc}");
    assert!(
        String::from_utf8_lossy(&text.stdout).contains("2 site(s)"),
        "{}",
        String::from_utf8_lossy(&text.stdout)
    );

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Widget#size", "-r", "dimension", "fixture.rb"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    assert!(after.contains("widget.dimension ||= 1"), "{after}");
}

/// An operator assignment whose receiver does not resolve is residue, as the
/// plain call would be: the rename moved the method it calls.
#[test]
fn an_unresolved_operator_assignment_is_residue() {
    let dir = fixture(
        "class Widget\n  attr_accessor :size\nend\n\ndef restock(other)\n  \
         other&.size += 1\nend\n",
    );
    let args = ["check", "Widget#size", "-r", "dimension", "fixture.rb"];
    let (text, doc) = rename_both_planes(dir.path(), &args);
    let residue = doc["residue"].as_array().expect("residue");
    assert_eq!(residue.len(), 1, "{doc}");
    assert_eq!(residue[0]["context"], "call", "{doc}");
    assert_eq!(residue[0]["line"], 6, "{doc}");
    let shown = String::from_utf8_lossy(&text.stdout).into_owned() + &stderr(&text);
    assert!(shown.contains("could not account for"), "{shown}");
    assert!(shown.contains("fixture.rb:6"), "{shown}");
}

/// A rename that moves the reader and not the writer cannot carry an operator
/// assignment, which calls both: the run refuses rather than half-move it.
#[test]
fn a_reader_only_rename_refuses_an_operator_assignment() {
    let source = "class Widget\n  def size\n    @size\n  end\n\n  def size=(v)\n    \
                  @size = v\n  end\n\n  def grow\n    self.size += 1\n  end\nend\n";
    let dir = fixture(source);
    let args = ["rewrite", "Widget#size", "-r", "dimension", "fixture.rb"];
    let (text, doc) = rename_both_planes(dir.path(), &args);
    assert_eq!(text.status.code(), Some(5), "{}", stderr(&text));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read"),
        source,
        "nothing is written"
    );
    let refused = doc["refused"].as_array().expect("refused");
    assert_eq!(refused.len(), 1, "{doc}");
    assert_eq!(refused[0]["line"], 11, "{doc}");
    assert!(stderr(&text).contains("line 11"), "{}", stderr(&text));
}

/// A directive accepting an operator-assignment site accepts part of a rename,
/// so the run refuses as it does for a plain call (D110).
#[test]
fn a_directive_on_an_operator_assignment_refuses_the_rename() {
    let source = "class Widget\n  attr_accessor :size\n\n  def grow\n    \
                  self.size += 1 # rwr:ignore Widget#size\n  end\nend\n";
    let dir = fixture(source);
    let args = ["rewrite", "Widget#size", "-r", "dimension", "fixture.rb"];
    let (text, doc) = rename_both_planes(dir.path(), &args);
    assert_eq!(text.status.code(), Some(5), "{}", stderr(&text));
    assert_eq!(doc["refused"].as_array().map(Vec::len), Some(1), "{doc}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read"),
        source
    );
}

/// Runs `rewrite Widget#size -r dimension .` in `dir`.
fn rename_size(dir: &std::path::Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", "Widget#size", "-r", "dimension", "."])
        .current_dir(dir)
        .output()
        .expect("binary runs")
}

/// An `attr_*` macro's method and its instance variable are one name: renaming
/// the macro's symbol without `@size` leaves `dimension` reading an ivar nothing
/// sets (D149).
#[test]
fn an_accessor_rename_moves_its_instance_variable() {
    let dir = fixture(
        "class Widget\n  attr_accessor :size\n\n  def initialize\n    @size   = 1\n  end\n\n  \
         def grow\n    @size  ||= 0\n    @size  += 1\n    @size + 1 if defined?(@size)\n  \
         end\n\n  def self.build\n    @size = 3\n  end\nend\n",
    );
    let out = rename_size(dir.path());
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = read(&dir, "fixture.rb");
    assert!(after.contains("attr_accessor :dimension"), "{after}");
    // Only the name is edited, so alignment survives.
    assert!(after.contains("@dimension   = 1"), "{after}");
    assert!(after.contains("@dimension  ||= 0"), "{after}");
    assert!(after.contains("@dimension  += 1"), "{after}");
    assert!(
        after.contains("@dimension + 1 if defined?(@dimension)"),
        "{after}"
    );
    // A class method's `@size` is the class object's variable, not the
    // accessor's, so it stays and is nothing to report.
    assert!(after.contains("def self.build\n    @size = 3"), "{after}");
    assert!(
        !stderr(&out).contains("could not account for"),
        "{}",
        stderr(&out)
    );
}

/// A subclass's methods run on the same objects, so its `@size` moves too --
/// from its own file, which names nothing but the parent.
#[test]
fn an_accessor_rename_moves_a_subclass_instance_variable() {
    let dir = files(&[
        ("widget.rb", "class Widget\n  attr_reader :size\nend\n"),
        (
            "gadget.rb",
            "class Gadget < Widget\n  def initialize\n    @size = 2\n  end\nend\n",
        ),
    ]);
    let out = rename_size(dir.path());
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(read(&dir, "gadget.rb").contains("@dimension = 2"));
    assert!(read(&dir, "widget.rb").contains("attr_reader :dimension"));
}

/// A reader-only macro backs its variable as surely as an accessor does.
#[test]
fn a_reader_rename_moves_its_instance_variable() {
    let dir = fixture(
        "class Widget\n  attr_reader :size\n\n  def initialize(dimension)\n    \
         @size = dimension\n  end\nend\n",
    );
    let out = rename_size(dir.path());
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = read(&dir, "fixture.rb");
    // A local of the new name is not the variable, so nothing collides.
    assert!(
        after.contains("def initialize(dimension)\n    @dimension = dimension"),
        "{after}"
    );
}

/// `instance_variable_get(:@size)` names the variable as data, which rwr does
/// not rewrite; it is reported.
#[test]
fn a_reflective_instance_variable_read_is_residue() {
    let dir = fixture(
        "class Widget\n  attr_accessor :size\n\n  def peek\n    \
         instance_variable_get(:@size)\n  end\nend\n",
    );
    let args = ["check", "Widget#size", "-r", "dimension", "fixture.rb"];
    let (text, doc) = rename_both_planes(dir.path(), &args);
    assert_eq!(text.status.code(), Some(1), "{}", stderr(&text));
    let residue = doc["residue"].as_array().expect("residue");
    assert_eq!(residue.len(), 1, "{doc}");
    assert_eq!(residue[0]["context"], "symbol", "{doc}");
    assert_eq!(residue[0]["line"], 5, "{doc}");
    assert!(stderr(&text).contains("fixture.rb:5"), "{}", stderr(&text));
}

/// A variable the class already uses under the new name would merge two
/// variables into one; the rename refuses, from whichever file holds it.
#[test]
fn an_instance_variable_collision_refuses() {
    let widget = "class Widget\n  attr_accessor :size\n\n  def initialize\n    @size = 1\n  \
                  end\nend\n";
    let gadget = "class Gadget < Widget\n  def reset\n    @dimension = 0\n  end\nend\n";
    let dir = files(&[("widget.rb", widget), ("gadget.rb", gadget)]);
    let out = rename_size(dir.path());
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert_eq!(read(&dir, "widget.rb"), widget, "nothing is written");
    assert!(stderr(&out).contains("@dimension"), "{}", stderr(&out));
    assert!(stderr(&out).contains("gadget.rb"), "{}", stderr(&out));
}

/// A superclass's `@size` is the same variable on every Widget, and renaming it
/// would reach the superclass's other children: neither move is right.
#[test]
fn an_instance_variable_an_ancestor_uses_refuses() {
    let base = "class Base\n  def initialize\n    @size = 1\n  end\nend\n";
    let widget = "class Widget < Base\n  attr_reader :size\nend\n";
    let dir = files(&[("base.rb", base), ("widget.rb", widget)]);
    let out = rename_size(dir.path());
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert_eq!(read(&dir, "widget.rb"), widget, "nothing is written");
    assert!(stderr(&out).contains("base.rb"), "{}", stderr(&out));

    // Two levels up, and through a module the grandparent includes: neither
    // file names Widget, so only an upward walk finds them.
    let root = "class Root\n  include Sizing\nend\n";
    let sizing = "module Sizing\n  def reset\n    @size = 0\n  end\nend\n";
    let middle = "class Middle < Root\nend\n";
    let widget = "class Widget < Middle\n  attr_reader :size\nend\n";
    let dir = files(&[
        ("root.rb", root),
        ("sizing.rb", sizing),
        ("middle.rb", middle),
        ("widget.rb", widget),
    ]);
    let out = rename_size(dir.path());
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(stderr(&out).contains("sizing.rb"), "{}", stderr(&out));
}

/// An assignment target -- a multiple assignment's, `rescue =>`'s -- cannot be
/// rewritten as a variable read, so the rename refuses rather than leave it.
#[test]
fn an_instance_variable_as_an_assignment_target_refuses() {
    for target in ["@size, @n = 1, 2", "go\n  rescue => @size\n    nil"] {
        let source = format!(
            "class Widget\n  attr_reader :size\n\n  def initialize\n    {target}\n  end\nend\n"
        );
        let dir = fixture(&source);
        let out = rename_size(dir.path());
        assert_eq!(out.status.code(), Some(5), "{target}: {}", stderr(&out));
        assert_eq!(read(&dir, "fixture.rb"), source, "nothing is written");
        assert!(
            stderr(&out).contains("is an assignment target"),
            "{}",
            stderr(&out)
        );
    }
}

/// A view's `@size` is its controller's variable, not the model's, and a bare
/// `@size` pattern is a search, not a rename: neither reports the variable.
#[test]
fn an_instance_variable_outside_the_rename_is_not_residue() {
    let dir = files(&[
        (
            "widget.rb",
            "class Widget\n  attr_reader :size\n\n  def initialize\n    @size = 1\n  end\nend\n",
        ),
        ("app/views/show.html.erb", "<p><%= @size %></p>\n"),
    ]);
    let args = ["check", "Widget#size", "-r", "dimension", "."];
    let (text, doc) = rename_both_planes(dir.path(), &args);
    assert_eq!(text.status.code(), Some(1), "{}", stderr(&text));
    assert_eq!(doc["residue"], serde_json::json!([]), "{doc}");

    let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["find", "@size", "widget.rb", "-j"])
        .current_dir(dir.path())
        .output()
        .expect("binary runs");
    assert_eq!(
        json(&out)["residue"],
        serde_json::json!([]),
        "{}",
        stderr(&out)
    );
}

/// A hand-written reader names its variable by convention only, so renaming
/// the method leaves `@size` where it is (D149).
#[test]
fn a_plain_def_rename_leaves_its_instance_variable() {
    let dir = fixture(
        "class Widget\n  def initialize\n    @size = 1\n  end\n\n  def size\n    @size\n  \
         end\nend\n",
    );
    let out = rename_size(dir.path());
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = read(&dir, "fixture.rb");
    assert!(after.contains("def dimension\n    @size\n"), "{after}");
    assert!(after.contains("@size = 1"), "{after}");
    assert!(
        !stderr(&out).contains("could not account for"),
        "{}",
        stderr(&out)
    );
}

/// The ivar sites are counted, and reported, the same way in both planes.
#[test]
fn an_instance_variable_rename_agrees_across_planes() {
    let dir = fixture(
        "class Widget\n  attr_accessor :size\n\n  def initialize\n    @size = 1\n  end\n\n  \
         def grow\n    @size + 1\n  end\n\n  before_save { @size }\nend\n",
    );
    let args = ["check", "Widget#size", "-r", "dimension", "fixture.rb"];
    let (text, doc) = rename_both_planes(dir.path(), &args);
    assert_eq!(text.status.code(), Some(1), "{}", stderr(&text));
    assert_eq!(doc["changed"][0]["sites"], 3, "{doc}");
    assert!(
        String::from_utf8_lossy(&text.stdout).contains("3 site(s)"),
        "{}",
        String::from_utf8_lossy(&text.stdout)
    );
    // A block in the class body may run on an instance or on the class; rwr
    // cannot place it, so it is reported rather than renamed.
    let residue = doc["residue"].as_array().expect("residue");
    assert_eq!(residue.len(), 1, "{doc}");
    assert_eq!(residue[0]["context"], "instance_variable", "{doc}");
    assert_eq!(residue[0]["line"], 12, "{doc}");
    assert!(
        stderr(&text).contains("1 instance_variable"),
        "{}",
        stderr(&text)
    );
    assert!(stderr(&text).contains("fixture.rb:12"), "{}", stderr(&text));
}

/// Runs `rewrite <designator> -r <new> .` in `dir`.
fn rename_in(dir: &std::path::Path, designator: &str, new: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rwr"))
        .args(["rewrite", designator, "-r", new, "."])
        .current_dir(dir)
        .output()
        .expect("binary runs")
}

/// A module's `attr_*` defines the method on every class that includes it, and
/// rwr does not follow the module into them: their `@size` can neither move nor
/// stay, and their `@dimension` would merge (D149).
#[test]
fn a_module_attr_rename_refuses_over_an_includers_instance_variable() {
    let shapes = [
        "module Sizeable\n  attr_accessor :size\nend\n",
        "module Sizeable\n  extend ActiveSupport::Concern\n  included do\n    \
         attr_accessor :size\n  end\nend\n",
    ];
    for sizeable in shapes {
        for body in ["@size = s", "@dimension = s"] {
            let widget = format!(
                "class Widget\n  include Sizeable\n  def initialize(s)\n    {body}\n  end\nend\n"
            );
            let dir = files(&[("sizeable.rb", sizeable), ("widget.rb", &widget)]);
            let out = rename_in(dir.path(), "Sizeable#size", "dimension");
            assert_eq!(out.status.code(), Some(5), "{body}: {}", stderr(&out));
            assert_eq!(read(&dir, "sizeable.rb"), sizeable, "nothing is written");
            assert!(stderr(&out).contains("widget.rb"), "{}", stderr(&out));
        }
    }

    // An includer's subclass, from a file that names only the includer.
    let sizeable = shapes[0];
    let dir = files(&[
        ("sizeable.rb", sizeable),
        ("widget.rb", "class Widget\n  include Sizeable\nend\n"),
        (
            "gadget.rb",
            "class Gadget < Widget\n  def a; @size; end\nend\n",
        ),
    ]);
    let out = rename_in(dir.path(), "Sizeable#size", "dimension");
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(stderr(&out).contains("gadget.rb"), "{}", stderr(&out));

    // Where no includer touches the variable, the module's own moves.
    let dir = files(&[
        (
            "sizeable.rb",
            "module Sizeable\n  attr_accessor :size\n  def grow; @size += 1; end\nend\n",
        ),
        ("widget.rb", "class Widget\n  include Sizeable\nend\n"),
    ]);
    let out = rename_in(dir.path(), "Sizeable#size", "dimension");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(read(&dir, "sizeable.rb").contains("@dimension += 1"));
}

/// The variable guard fails closed (D149): a module attr's `@size` that the
/// rename neither moves nor can prove belongs to another object refuses, by
/// whatever route the object came to carry it.
#[test]
fn a_module_attr_rename_refuses_where_it_cannot_place_the_variable() {
    let sizeable = "module Sizeable\n  attr_accessor :size\nend\n";
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "a module that includes the anchor",
            &[
                ("measured.rb", "module Measured\n  include Sizeable\nend\n"),
                (
                    "widget.rb",
                    "class Widget\n  include Measured\n  def area; @size; end\nend\n",
                ),
            ],
        ),
        (
            "extend",
            &[(
                "widget.rb",
                "class Widget\n  extend Sizeable\n  def self.area; @size; end\nend\n",
            )],
        ),
        (
            "an includer's base class",
            &[
                ("base.rb", "class Base\n  def area; @size; end\nend\n"),
                ("big.rb", "class Big < Base\n  include Sizeable\nend\n"),
            ],
        ),
        (
            "send(:include)",
            &[(
                "widget.rb",
                "class Widget\n  send(:include, Sizeable)\n  def area; @size; end\nend\n",
            )],
        ),
        (
            "an anonymous class",
            &[(
                "tiny.rb",
                "Tiny = Class.new do\n  include Sizeable\n  def f; @size; end\nend\n",
            )],
        ),
        (
            "a compact class whose short name has two meanings",
            &[
                ("admin.rb", "module Admin\n  module Sizeable\n  end\nend\n"),
                (
                    "widget.rb",
                    "class Admin::Widget\n  include Sizeable\n  def area; @size; end\nend\n",
                ),
            ],
        ),
    ];
    for (shape, extra) in cases {
        let mut all = vec![("sizeable.rb", sizeable)];
        all.extend_from_slice(extra);
        let dir = files(&all);
        let out = rename_in(dir.path(), "Sizeable#size", "dimension");
        assert_eq!(out.status.code(), Some(5), "{shape}: {}", stderr(&out));
        assert_eq!(
            read(&dir, "sizeable.rb"),
            sizeable,
            "{shape}: nothing is written"
        );
    }

    // The module object's own variable, when the module extends itself.
    let own = "module Sizeable\n  extend self\n  attr_accessor :size\n  @size = 4\nend\n";
    let dir = files(&[("sizeable.rb", own)]);
    let out = rename_in(dir.path(), "Sizeable#size", "dimension");
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));

    // An unrelated class's `@size`, and a DSL block in one, are proven
    // another object's and stay.
    let dir = files(&[
        ("sizeable.rb", sizeable),
        ("widget.rb", "class Widget\n  include Sizeable\nend\n"),
        (
            "other.rb",
            "class Other\n  def a; @size; end\n  scope -> { @size }\nend\n",
        ),
        (
            "spec.rb",
            "describe Other do\n  before { @size = 1 }\nend\n",
        ),
    ]);
    let out = rename_in(dir.path(), "Sizeable#size", "dimension");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(read(&dir, "sizeable.rb").contains(":dimension"));
}

/// The same guard for a `class << self` attr: reflection on the class, and a
/// module it extends, use the class-level variable.
#[test]
fn a_singleton_attr_rename_refuses_where_it_cannot_place_the_variable() {
    let widget = "class Widget\n  class << self\n    attr_accessor :size\n  end\nend\n";
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "reflection naming the old variable",
            &[("conf.rb", "Widget.instance_variable_set(:@size, 3)\n")],
        ),
        (
            "reflection naming the new one",
            &[(
                "reset.rb",
                "class Widget\n  class << self\n    def reset; instance_variable_set(:@dimension, 0); end\n  end\nend\n",
            )],
        ),
        (
            "a module it extends",
            &[
                (
                    "helpers.rb",
                    "module Helpers\n  def double; @size * 2; end\nend\n",
                ),
                ("ext.rb", "class Widget\n  extend Helpers\nend\n"),
            ],
        ),
    ];
    for (shape, extra) in cases {
        let mut all = vec![("widget.rb", widget)];
        all.extend_from_slice(extra);
        let dir = files(&all);
        let out = rename_in(dir.path(), "Widget.size", "dimension");
        assert_eq!(out.status.code(), Some(5), "{shape}: {}", stderr(&out));
        assert_eq!(
            read(&dir, "widget.rb"),
            widget,
            "{shape}: nothing is written"
        );
    }
}

/// A `class << self` `attr_accessor` defines the class's writer too, so its
/// rename carries `Widget.size = 3` and `self.size = 2` as the instance side
/// carries `w.size = 3`; a hand-written `def self.size=` keeps its callers.
#[test]
fn a_singleton_attr_rename_carries_the_writer_call_sites() {
    let widget = "class Widget\n  class << self\n    attr_accessor :size\n  end\n  \
                  def self.setup; self.size = 2; end\nend\n";
    let user = "Widget.size = 3\nWidget.size += 1\np Widget.size\n";
    let dir = files(&[("widget.rb", widget), ("user.rb", user)]);
    let out = rename_in(dir.path(), "Widget.size", "dimension");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(read(&dir, "widget.rb").contains("self.dimension = 2"));
    assert_eq!(
        read(&dir, "user.rb"),
        "Widget.dimension = 3\nWidget.dimension += 1\np Widget.dimension\n"
    );

    let widget = "class Widget\n  def self.size=(v); end\n  def self.size; end\nend\n";
    let dir = files(&[("widget.rb", widget), ("user.rb", "Widget.size = 3\n")]);
    let out = rename_in(dir.path(), "Widget.size", "dimension");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(read(&dir, "user.rb"), "Widget.size = 3\n");
}

/// A block sent to the anchor class from outside it runs as the class or its
/// instances, where rwr cannot carry the variable.
#[test]
fn an_instance_attr_rename_refuses_over_a_block_sent_to_the_class() {
    let widget = "class Widget\n  attr_accessor :size\nend\n";
    for outside in [
        "Widget.class_eval do\n  def g; @size; end\nend\n",
        "Widget.send(:define_method, :h) { @size }\n",
    ] {
        let dir = files(&[("widget.rb", widget), ("ext.rb", outside)]);
        let out = rename_in(dir.path(), "Widget#size", "dimension");
        assert_eq!(out.status.code(), Some(5), "{outside}: {}", stderr(&out));
        assert_eq!(read(&dir, "widget.rb"), widget, "nothing is written");
        assert!(stderr(&out).contains("ext.rb"), "{}", stderr(&out));
    }
}

/// An `attr_*` cannot declare `big?` (NameError when the class loads), so an
/// attr rename to a predicate or bang name refuses; a `def` rename to one does
/// not.
#[test]
fn an_attr_rename_to_a_predicate_refuses() {
    for new in ["big?", "big!"] {
        for macro_name in ["attr_accessor", "attr_reader"] {
            let source =
                format!("class Widget\n  {macro_name} :size\n  def a; @size + 1; end\nend\n");
            let dir = fixture(&source);
            let out = rename_in(dir.path(), "Widget#size", new);
            assert_eq!(out.status.code(), Some(5), "{new}: {}", stderr(&out));
            assert_eq!(read(&dir, "fixture.rb"), source, "nothing is written");
            assert!(stderr(&out).contains("attr_*"), "{}", stderr(&out));
        }
    }
    let dir = fixture("class Widget\n  def size; 1; end\nend\n");
    let out = rename_in(dir.path(), "Widget#size", "big?");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(read(&dir, "fixture.rb").contains("def big?; 1; end"));
}

/// An `attr_*` in `class << self` reads the class object's variable, which rwr
/// does not carry; where it is used, the rename refuses rather than leave it.
#[test]
fn a_singleton_attr_rename_refuses_over_its_class_variable() {
    let uses = [
        "  class << self\n    def a; @size; end\n  end\n",
        "  def self.b; @size ||= 3; end\n",
        "  @size = 1\n",
        "  def self.c; @dimension; end\n",
    ];
    for used in uses {
        let source =
            format!("class Widget\n  class << self\n    attr_accessor :size\n  end\n{used}end\n");
        let dir = fixture(&source);
        let out = rename_in(dir.path(), "Widget.size", "dimension");
        assert_eq!(out.status.code(), Some(5), "{used}: {}", stderr(&out));
        assert_eq!(read(&dir, "fixture.rb"), source, "nothing is written");
    }

    // An instance's `@size` is another variable, and stays.
    let dir = fixture(
        "class Widget\n  class << self\n    attr_accessor :size\n  end\n  def a; @size; end\nend\n",
    );
    let out = rename_in(dir.path(), "Widget.size", "dimension");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = read(&dir, "fixture.rb");
    assert!(after.contains("attr_accessor :dimension"), "{after}");
    assert!(after.contains("def a; @size; end"), "{after}");
}

/// A `Class.new(Widget) do ... end` subclass has no class keyword to place its
/// `@size` by; rwr cannot move it, so the rename refuses rather than drop it.
#[test]
fn an_instance_variable_in_an_anonymous_subclass_refuses() {
    let widget = "class Widget\n  attr_accessor :size\n  def a; @size; end\nend\n";
    let tiny = "Tiny = Class.new(Widget) do\n  def f; @size; end\nend\n";
    let dir = files(&[("widget.rb", widget), ("tiny.rb", tiny)]);
    let out = rename_size(dir.path());
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert_eq!(read(&dir, "widget.rb"), widget, "nothing is written");
    assert!(stderr(&out).contains("tiny.rb"), "{}", stderr(&out));
}

/// `instance_variable_set(:@dimension, ...)` names the new variable as surely
/// as `@dimension` does, so it collides the same way.
#[test]
fn a_reflective_use_of_the_new_name_refuses() {
    for reach in [
        "instance_variable_set(:@dimension, 1)",
        "instance_variable_get(\"@dimension\")",
    ] {
        let source = format!(
            "class Widget\n  attr_accessor :size\n  def a; @size; end\n  def b; {reach}; end\nend\n"
        );
        let dir = fixture(&source);
        let out = rename_size(dir.path());
        assert_eq!(out.status.code(), Some(5), "{reach}: {}", stderr(&out));
        assert_eq!(read(&dir, "fixture.rb"), source, "nothing is written");
        assert!(stderr(&out).contains("@dimension"), "{}", stderr(&out));
    }
}

/// D129. A bare `**` forwards on disk what the pattern's `**` matched, in
/// source order, and a template sigil `match:` lacks is a rule error (exit 3).
#[test]
fn a_bare_double_splat_forwards_the_entries_it_matched() {
    let dir = fixture("s.to_return(body: 'x', status: 200, headers: h)\n");
    let file = dir.path().join("fixture.rb");
    let out = rwr(&[
        "rewrite",
        "$S.to_return(status: 200, **)",
        "-r",
        "$S.to_return(**)",
        file.to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(&file).expect("read back"),
        "s.to_return(body: 'x', headers: h)\n"
    );

    let out = rwr(&[
        "check",
        "$S.to_return(status: 200)",
        "-r",
        "$S.to_return(**)",
        file.to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("bare `**`"), "{}", stderr(&out));
}

/// D131. One rule covers a status written as an integer or a string, which
/// took two rules that differed only in that literal.
#[test]
fn a_value_list_collapses_rules_that_differ_by_a_literal() {
    let dir = tempfile::tempdir().expect("temp dir");
    let rule = rule_with(
        dir.path(),
        "status.yml",
        r#"id: t/status-200
match: '$S.$M(status: $V, **)'
where:
  $M: { name: [to_return, to_return_json] }
  $V: { value: [200, '"200"'] }
rewrite: '$S.$M(**)'
tests:
  - input: "stub.to_return(status: 200, body: 'ok')\n"
    output: "stub.to_return(body: 'ok')\n"
  - input: "stub.to_return_json(status: \"200\", body: {})\n"
    output: "stub.to_return_json(body: {})\n"
  - input: "stub.to_return(status: 404, body: '')\n"
    unchanged: true
"#,
    );
    let out = test_run(dir.path(), &rule);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    // A capture that binds a method name has no literal to compare.
    let bad = rule_with(
        dir.path(),
        "bad.yml",
        "id: t/bad\nmatch: $R.$M\nwhere:\n  $M: { value: ['1'] }\n\
         tests:\n  - input: \"a.b\\n\"\n    finds: 0\n",
    );
    let out = test_run(dir.path(), &bad);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("`value:`"), "{}", stderr(&out));
}

/// The `prefix:` template from docs/writing-rules.md: it flags a patch of the
/// package's own modules, and a target whose value needs evaluating is declined
/// by name.
#[test]
fn a_prefix_rule_flags_patching_your_own_package() {
    let rule = "\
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
";
    let dir = files(&[
        ("own-patch.yml", rule),
        (
            "test_widget.py",
            "@mock.patch('our_pkg.billing.charge')\n\
             def test_a(charge): pass\n\
             with patch(\"our_pkg:clock\", now): pass\n\
             mock.patch('os.environ')\n\
             mock.patch(f'our_pkg.{name}')\n\
             mock.patch('our_pkg.'\n    'clock')\n\
             client.patch('/our_pkg/widgets')\n\
             mock.patch(b'our_pkg.clock')\n",
        ),
    ]);
    let out = rwr(&[
        "check",
        &arg(&dir, "own-patch.yml"),
        &arg(&dir, "test_widget.py"),
        "-e",
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    let lines: Vec<_> = doc["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .map(|f| f["line"].as_u64().unwrap())
        .collect();
    assert_eq!(lines, [1, 3, 6], "{doc}");
    let declined: Vec<_> = doc["rejections"]
        .as_array()
        .expect("rejections")
        .iter()
        .filter(|r| r["constraint"] == "prefix")
        .map(|r| r["line"].as_u64().unwrap())
        .collect();
    assert_eq!(declined, [4, 5, 8, 9], "{doc}");
}

/// Ruby reads `prefix:` the same way, and refuses it on a capture that can only
/// ever hold a name.
#[test]
fn a_ruby_prefix_reads_the_value_and_refuses_a_name_slot() {
    let dir = files(&[
        (
            "stub.yml",
            "match: stub_const($C, *$A)\nwhere:\n  $C: { prefix: ['OurPkg::'] }\n",
        ),
        (
            "widget_spec.rb",
            "stub_const(\"OurPkg::Widget\", 1)\n\
             stub_const('Other::Widget', 1)\n\
             stub_const(\"OurPkg::#{name}\", 1)\n",
        ),
        (
            "bad.yml",
            "match: $R.$M(*$A)\nwhere:\n  $M: { prefix: [stub] }\n",
        ),
    ]);
    let out = rwr(&[
        "check",
        &arg(&dir, "stub.yml"),
        &arg(&dir, "widget_spec.rb"),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["findings"].as_array().map(Vec::len), Some(1), "{doc}");
    assert_eq!(doc["findings"][0]["line"], 1);

    let out = rwr(&["check", &arg(&dir, "bad.yml"), &arg(&dir, "widget_spec.rb")]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("`prefix:`"), "{}", stderr(&out));
}

/// A `def` the rule just rewrote is accounted for: residue lists only what it
/// left alone, here the call site.
#[test]
fn a_rewritten_def_is_not_its_own_residue() {
    let dir = fixture("def fetch(a, b = 1)\n  a\nend\nfetch(1)\n");
    let file = dir.path().join("fixture.rb");
    let out = rwr(&[
        "rewrite",
        "def fetch($A, $B = _, *) = _",
        "-r",
        "def fetch($A, *) = _",
        file.to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(&file).expect("read back"),
        "def fetch(a)\n  a\nend\nfetch(1)\n"
    );
    let err = stderr(&out);
    assert!(!err.contains("Definition"), "{err}");
    assert!(err.contains("Call: fetch(1)"), "{err}");
}

/// A `def` rewrite that keeps the method's name is not a rename: its refusal
/// gives its own reason, not the atomic-rename one.
#[test]
fn a_refused_def_rewrite_that_keeps_its_name_is_not_a_rename() {
    let dir = fixture("def fetch(b:, a:)\n  1\nend\n");
    let file = dir.path().join("fixture.rb");
    let out = rwr(&[
        "rewrite",
        "def fetch(a:, b:) = _",
        "-r",
        "def fetch(b:, a:) = _",
        file.to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(!err.contains("rename"), "{err}");
    assert!(err.contains("rwr: refused "), "{err}");
}

/// `foo(*, **)` is one match per call, so a rewrite through it finishes in one
/// run instead of asking for a rerun that changes nothing.
#[test]
fn a_splat_beside_a_hash_rest_matches_each_call_once() {
    let dir = fixture("foo(1, a: 2)\nfoo(a: 1)\n");
    let file = dir.path().join("fixture.rb");
    let out = rwr(&["find", "foo(*, **)", file.to_str().expect("utf8")]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(String::from_utf8_lossy(&out.stdout).lines().count(), 2);

    let out = rwr(&[
        "rewrite",
        "foo(*, **)",
        "-r",
        "bar(*, **)",
        file.to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(&file).expect("read back"),
        "bar(1, a: 2)\nbar(a: 1)\n"
    );
}

/// A temp directory holding the named files.
fn files(entries: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    for (name, source) in entries {
        let path = dir.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(path, source).expect("write");
    }
    dir
}

fn json(out: &Output) -> serde_json::Value {
    serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("json")
}

/// Python find, end to end: matches labelled `python`, and the report names
/// what it searched and what it does not compute -- residue left absent would
/// read as "nothing left over".
#[test]
fn python_find_reports_matches_and_what_it_does_not_compute() {
    let dir = files(&[(
        "app/widget.py",
        "w = Widget.objects.filter(a, b).first()\nv = q.filter().first(1)\n",
    )]);
    let path = dir.path().to_str().unwrap();
    let out = rwr(&["find", "$X.filter(*$A).first()", path, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    let matches = doc["matches"].as_array().expect("matches");
    assert_eq!(matches.len(), 1, "{doc}");
    assert_eq!(matches[0]["lang"], "python");
    assert_eq!(matches[0]["line"], 1);
    assert_eq!(matches[0]["byte_start"], 4);
    assert_eq!(doc["languages"], serde_json::json!(["python"]));
    let not_computed: Vec<&str> = doc["not_computed"]
        .as_array()
        .expect("not_computed")
        .iter()
        .filter_map(|n| n["what"].as_str())
        .collect();
    assert_eq!(not_computed, ["residue"]);
    // Absent, not empty: empty would claim rwr looked and found nothing.
    assert!(doc.get("residue").is_none(), "{doc}");
    // A Python-only repo says nothing about Ruby.
    assert_eq!(doc["not_searched"], serde_json::json!([]));

    let text = rwr(&["find", "$X.filter(*$A).first()", path]);
    assert!(
        stderr(&text).contains("not computed for Python"),
        "{}",
        stderr(&text)
    );
    assert!(!stderr(&text).contains("Ruby"), "{}", stderr(&text));
}

/// A simple statement is a Python `find` pattern, matched at any depth; in a
/// mixed tree a statement both languages parse is searched in both.
#[test]
fn python_find_matches_a_simple_statement() {
    let dir = files(&[
        (
            "app/widget.py",
            "def go(x):\n    if x:\n        return None\n    y = None; return\n",
        ),
        ("app/widget.rb", "def go\n  return None\nend\n"),
    ]);
    let path = dir.path().to_str().unwrap();
    let out = rwr(&["find", "return None", path, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    let found: Vec<(String, u64)> = doc["matches"]
        .as_array()
        .expect("matches")
        .iter()
        .map(|m| {
            (
                m["lang"].as_str().unwrap().to_string(),
                m["line"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [("python".to_string(), 3), ("ruby".to_string(), 2)],
        "{doc}"
    );
    assert_eq!(doc["not_searched"], serde_json::json!([]), "{doc}");

    // Indentation a copy-paste brought along is trimmed, as in a template.
    let out = rwr(&["find", "        return None\n", path, "-j"]);
    assert_eq!(json(&out)["matches"].as_array().map(Vec::len), Some(2));

    let out = rwr(&["find", "--lang", "python", "$V = None", path, "-j"]);
    let doc = json(&out);
    assert_eq!(doc["matches"][0]["line"], 4, "{doc}");
    // The statement alone: not its `;` sibling.
    assert_eq!(doc["matches"][0]["byte_start"], 45, "{doc}");
    assert_eq!(doc["matches"][0]["byte_end"], 53, "{doc}");
}

/// A directive means the same in Python as in Ruby under `find`: a bare
/// pattern has no rule id to name, so neither language's directives suppress,
/// go stale or report unknown -- and every match is still listed (D72).
#[test]
fn python_find_treats_directives_as_ruby_find_does() {
    let dir = files(&[
        (
            "a.rb",
            "# rwr:ignore style/no-sleep\nsleep(1)\nsleep(2) # rwr:ignore\n",
        ),
        (
            "a.py",
            "# rwr:ignore style/no-sleep\nsleep(1)\nsleep(2)  # rwr:ignore\n",
        ),
    ]);
    let path = dir.path().to_str().unwrap();
    let out = rwr(&["find", "sleep($X)", path, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    let langs: Vec<&str> = doc["matches"]
        .as_array()
        .expect("matches")
        .iter()
        .filter_map(|m| m["lang"].as_str())
        .collect();
    assert_eq!(langs, ["python", "python", "ruby", "ruby"], "{doc}");
    for field in [
        "suppressed",
        "stale_suppressions",
        "unknown_suppressions",
        "malformed_directives",
    ] {
        assert_eq!(doc[field], serde_json::json!([]), "{field}: {doc}");
    }
    let text = rwr(&["find", "sleep($X)", path]);
    assert!(!stderr(&text).contains("rwr:ignore"), "{}", stderr(&text));
}

/// Runs, repeated metavariables and nesting, through the binary.
#[test]
fn python_pattern_semantics_reach_the_cli() {
    let dir = files(&[("m.py", "f()\nf(1, 2)\nx == x\nx == y\ng(g(1))\nf(1, k=2)\n")]);
    let cases: &[(&str, &[u64])] = &[
        // A lone run takes keyword arguments too, as in Ruby.
        ("f(*$A)", &[1, 2, 6]),
        // Naming a keyword makes `*` positional only.
        ("f(*$A, j=_)", &[]),
        ("$X == $X", &[3]),
        // Nested matches are all reported (D15).
        ("g($X)", &[5, 5]),
    ];
    for (pattern, lines) in cases {
        let out = rwr(&["find", pattern, dir.path().to_str().unwrap(), "-J"]);
        let doc = json(&out);
        let got: Vec<u64> = doc["matches"]
            .as_array()
            .expect("matches")
            .iter()
            .filter_map(|m| m["line"].as_u64())
            .collect();
        assert_eq!(got, *lines, "{pattern}: {doc}");
    }
}

/// A Python file that does not parse is named, not silently passed over.
#[test]
fn an_unparseable_python_file_is_reported() {
    let dir = files(&[("ok.py", "f(1)\n"), ("broken.py", "def broken(:\n")]);
    let path = dir.path().to_str().unwrap();
    let out = rwr(&["find", "f($X)", path, "-j"]);
    assert_eq!(out.status.code(), Some(0), "a match still succeeds");
    let unparsed = json(&out)["unparsed"].to_string();
    assert!(unparsed.contains("broken.py"), "{unparsed}");

    let none = rwr(&["find", "nope($X)", path]);
    assert_eq!(none.status.code(), Some(1));
    assert!(
        stderr(&none).contains("1 Python file(s) did not parse"),
        "{}",
        stderr(&none)
    );
}

/// A comment after a call's last argument is outside what `*$A` captured, so
/// the rewrite refuses rather than delete it, and the reason says where it is.
#[test]
fn a_python_comment_after_the_last_argument_refuses_and_says_why() {
    let src = "x = f(a, b  # note\n)\n";
    let dir = files(&[("m.py", src)]);
    let out = rwr(&[
        "rewrite",
        "f(*$A)",
        "-r",
        "g(*$A)",
        &arg(&dir, "m.py"),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let reason = json(&out)["refused"][0]["reason"].to_string();
    assert!(reason.contains("after the last"), "{reason}");
    assert_eq!(read(&dir, "m.py"), src);

    // A comment before a capture the template drops sits between captures,
    // not after the last one.
    let src = "x = f(a,  # first\n      b)\n";
    let dir = files(&[("m.py", src)]);
    let out = rwr(&[
        "rewrite",
        "f($A, $B)",
        "-r",
        "g($A)",
        &arg(&dir, "m.py"),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let reason = json(&out)["refused"][0]["reason"].to_string();
    assert!(reason.contains("inside the match"), "{reason}");
    assert_eq!(read(&dir, "m.py"), src);
}

/// A method designator over Python files suggests the Python expression that
/// finds the attribute, and that suggestion works.
#[test]
fn a_designator_over_python_suggests_what_works() {
    let dir = files(&[("m.py", "x = account.display_name\n")]);
    let path = dir.path().to_str().unwrap();
    let out = rwr(&["find", "Account#display_name", path]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("`$X.display_name`"),
        "{}",
        stderr(&out)
    );

    let suggested = rwr(&["find", "$X.display_name", "--lang", "python", path]);
    assert_eq!(suggested.status.code(), Some(0), "{}", stderr(&suggested));

    // A Ruby method name that is no Python name gets no suggestion to copy.
    let out = rwr(&["find", "Account#valid?", path]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(!stderr(&out).contains("`$X.valid?`"), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("Python expression"),
        "{}",
        stderr(&out)
    );
}

/// Patterns Python find cannot honour are refused up front, exit 3.
#[test]
fn python_patterns_it_cannot_match_are_refused() {
    let dir = files(&[("m.py", "x = 1\n")]);
    let cases = [
        ("def $F(): pass", "compound statements"),
        ("x = 1\ny = 2", "one statement"),
        ("[$X for y in z]", "comprehension"),
    ];
    for (pattern, needle) in cases {
        let out = rwr(&["find", pattern, dir.path().to_str().unwrap()]);
        assert_eq!(out.status.code(), Some(3), "{pattern}");
        assert!(stderr(&out).contains(needle), "{pattern}: {}", stderr(&out));
    }
}

/// A Ruby-only repo answers exactly as it did before Python existed: the same
/// stdout and stderr with or without `--lang ruby`, and no word of Python.
#[test]
fn a_ruby_only_repo_is_unchanged_by_python_support() {
    let dir = fixture("class Foo\n  def bar\n    return nil\n  end\nend\n");
    let path = dir.path().to_str().unwrap();
    for pattern in ["return nil", "$A if $B else $C", "Foo#bar"] {
        let plain = rwr(&["find", pattern, path]);
        let ruby = rwr(&["find", "--lang", "ruby", pattern, path]);
        assert_eq!(plain.status.code(), ruby.status.code(), "{pattern}");
        assert_eq!(plain.stdout, ruby.stdout, "{pattern}");
        assert_eq!(plain.stderr, ruby.stderr, "{pattern}");
        assert!(
            !stderr(&plain).contains("Python"),
            "{pattern}: {}",
            stderr(&plain)
        );
    }
    // Asking for a language with no files here searches nothing: exit 1, not
    // a pattern error with nothing to say.
    let absent = rwr(&["find", "--lang", "python", "foo($X)", path]);
    assert_eq!(absent.status.code(), Some(1), "{}", stderr(&absent));
    // Invalid Ruby, valid Python: still the Ruby pattern error it always was.
    assert_eq!(
        rwr(&["find", "$A if $B else $C", path]).status.code(),
        Some(3)
    );
}

/// One pattern, both languages, each match labelled.
#[test]
fn a_mixed_repo_searches_both_languages() {
    let dir = files(&[("a.rb", "def foo(x); end\nfoo(1)\n"), ("b.py", "foo(2)\n")]);
    let path = dir.path().to_str().unwrap();
    let out = rwr(&["find", "foo($X)", path, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    let langs: Vec<&str> = doc["matches"]
        .as_array()
        .expect("matches")
        .iter()
        .filter_map(|m| m["lang"].as_str())
        .collect();
    assert_eq!(langs, ["ruby", "python"], "{doc}");
    assert_eq!(doc["languages"], serde_json::json!(["ruby", "python"]));
    // Ruby's residue stands; `not_computed` says Python's was not looked for.
    assert_eq!(doc["residue"].as_array().map(Vec::len), Some(1), "{doc}");

    let only = json(&rwr(&["find", "--lang", "python", "foo($X)", path, "-j"]));
    assert_eq!(only["matches"].as_array().map(Vec::len), Some(1));
    assert!(only.get("residue").is_none(), "{only}");
}

/// A pattern valid in only one language searches that one, and counts the
/// files of the other it did not search.
#[test]
fn a_mixed_repo_counts_files_the_pattern_cannot_search() {
    let dir = files(&[
        ("a.rb", "s[1]\n"),
        ("b.rb", "t\n"),
        ("c.py", "x = 1 if c else 2\n"),
    ]);
    let path = dir.path().to_str().unwrap();
    let out = rwr(&["find", "$A if $B else $C", path, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["languages"], serde_json::json!(["python"]));
    assert_eq!(doc["not_searched"][0]["lang"], "ruby");
    assert_eq!(doc["not_searched"][0]["files"], 2);

    let text = rwr(&["find", "$A if $B else $C", path]);
    assert!(
        stderr(&text).contains("2 Ruby file(s) not searched"),
        "{}",
        stderr(&text)
    );
}

/// A method designator is Ruby's notation: refused when only Python was asked
/// for, and in a mixed repo it searches Ruby and says Python was not searched.
#[test]
fn a_designator_is_ruby_only() {
    let dir = files(&[
        ("a.rb", "class Account\n  def foo; end\nend\n"),
        ("b.py", "x\n"),
    ]);
    let path = dir.path().to_str().unwrap();
    let refused = rwr(&["find", "--lang", "python", "Account#foo", path]);
    assert_eq!(refused.status.code(), Some(5), "{}", stderr(&refused));

    let doc = json(&rwr(&["find", "Account#foo", path, "-j"]));
    assert_eq!(doc["languages"], serde_json::json!(["ruby"]));
    assert_eq!(doc["not_searched"][0]["lang"], "python");
    assert_eq!(doc["not_searched"][0]["files"], 1);

    // `Klass.name` is also a Python attribute, and with only Python asked for
    // it is read as one.
    let attr = files(&[("m.py", "Account.foo\n")]);
    let out = rwr(&[
        "find",
        "--lang",
        "python",
        "Account.foo",
        attr.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

/// Vendored Python is skipped by default, like vendored Ruby.
#[test]
fn vendored_python_is_skipped_unless_asked_for() {
    let dir = files(&[
        ("app.py", "f(1)\n"),
        ("venv/lib/x.py", "f(2)\n"),
        ("pkg/__pycache__/y.py", "f(3)\n"),
        // A package named like a Rails directory is ordinary source.
        ("log/z.py", "f(4)\n"),
    ]);
    let path = dir.path().to_str().unwrap();
    let count = |out: &Output| json(out)["matches"].as_array().map(Vec::len);
    assert_eq!(count(&rwr(&["find", "f($X)", path, "-j"])), Some(2));
    assert_eq!(
        count(&rwr(&["find", "f($X)", path, "-j", "--include-vendored"])),
        Some(4)
    );
}

/// `--diff` scopes Python matches by their lines, as it does Ruby's.
#[test]
fn diff_scoping_applies_to_python() {
    let dir = files(&[("app.py", "f(1)\n")]);
    let path = dir.path();
    git(path, &["init", "-q", "--initial-branch=main", "."]);
    git(path, &["config", "user.email", "t@e.st"]);
    git(path, &["config", "user.name", "t"]);
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "base"]);
    std::fs::write(path.join("app.py"), "f(1)\nf(2)\n").expect("write");

    let out = rwr(&["find", "f($X)", path.to_str().unwrap(), "--diff", "-j"]);
    let lines: Vec<u64> = json(&out)["matches"]
        .as_array()
        .expect("matches")
        .iter()
        .filter_map(|m| m["line"].as_u64())
        .collect();
    assert_eq!(lines, [2], "only the added line");
}

// ------------------------------------------------------- Python check/rewrite

fn read(dir: &tempfile::TempDir, name: &str) -> String {
    std::fs::read_to_string(dir.path().join(name)).expect("readable")
}

fn arg(dir: &tempfile::TempDir, name: &str) -> String {
    dir.path().join(name).to_str().expect("utf-8").to_string()
}

const HAS_KEY: &str = "lang: python\nid: py/has-key\nmatch: $D.has_key($K)\nrewrite: $K in $D\n";

/// A `lang: python` rule file rewrites Python files, and the report is the
/// one `check` always gave, with the languages it ran.
#[test]
fn a_python_rule_file_rewrites_with_a_full_report() {
    let dir = files(&[
        ("rule.yml", HAS_KEY),
        (
            "app/widget.py",
            "if d.has_key(k):\n    pass\nx = e.has_key(1)\n",
        ),
        ("app/widget.rb", "d.has_key(k)\n"),
    ]);
    let (rule, app) = (arg(&dir, "rule.yml"), arg(&dir, "app"));
    let check = rwr(&["check", &rule, &app, "-j"]);
    assert_eq!(check.status.code(), Some(1), "{}", stderr(&check));
    let out = rwr(&["rewrite", &rule, &app, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["schema"], 9);
    assert_eq!(doc["languages"], serde_json::json!(["python"]));
    assert_eq!(doc["not_computed"], serde_json::json!([]));
    let changed = doc["changed"].as_array().expect("changed");
    assert_eq!(changed.len(), 1, "{doc}");
    assert_eq!(changed[0]["sites"], 2);
    assert_eq!(changed[0]["rules"][0]["rule"], "py/has-key");
    assert_eq!(changed[0]["at"][1]["replacement"], "x = 1 in e");
    assert_eq!(
        read(&dir, "app/widget.py"),
        "if k in d:\n    pass\nx = 1 in e\n"
    );
    // A Python rule never touches Ruby.
    assert_eq!(read(&dir, "app/widget.rb"), "d.has_key(k)\n");
}

/// A statement rule checks, honours `where:` and directives, and runs its
/// fixtures, as an expression rule does.
#[test]
fn a_python_statement_rule_checks() {
    let rule = "lang: python\nid: py/swallow\nmatch: $V = $R.$M()\nwhere:\n  $M: { name_not: [close] }\ntests:\n  - input: \"x = a.go()\\n\"\n    finds: 1\n  - input: \"f(a.go())\\n\"\n    finds: 0\n";
    let dir = files(&[
        ("rule.yml", rule),
        (
            "app/widget.py",
            "def go(a):\n    x = a.run()\n    y = a.close()\n    z = a.run()  # rwr:ignore py/swallow\n",
        ),
    ]);
    let (rule, app) = (arg(&dir, "rule.yml"), arg(&dir, "app"));
    let out = rwr(&["check", &rule, &app, "-j"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    let findings = doc["findings"].as_array().expect("findings");
    assert_eq!(findings.len(), 1, "{doc}");
    assert_eq!(findings[0]["line"], 2, "{doc}");
    assert_eq!(findings[0]["col"], 5, "{doc}");
    assert_eq!(doc["suppressed"].as_array().unwrap().len(), 1, "{doc}");

    let out = rwr(&["test", &rule, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

/// A statement template rewrites a whole statement; where the match is part
/// of a larger expression, the file is refused and named.
#[test]
fn a_python_statement_template_rewrites_whole_statements() {
    let dir = files(&[
        ("t/test_a.py", "def test():\n    eq_(a, b)  # why\n"),
        ("t/test_b.py", "x = eq_(a, b)\n"),
    ]);
    let path = arg(&dir, "t");
    let out = rwr(&[
        "rewrite",
        "eq_($A, $B)",
        "-r",
        "assert $A == $B",
        &path,
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert_eq!(
        read(&dir, "t/test_a.py"),
        "def test():\n    assert a == b  # why\n"
    );
    assert_eq!(read(&dir, "t/test_b.py"), "x = eq_(a, b)\n");
    let doc = json(&out);
    let refused = doc["refused"].as_array().expect("refused");
    assert_eq!(refused.len(), 1, "{doc}");
    assert!(
        refused[0]["reason"]
            .as_str()
            .unwrap()
            .contains("not a whole statement"),
        "{doc}"
    );
}

/// An inline pattern runs on each language it is valid in, and names the
/// files of a language it is not valid in.
#[test]
fn an_inline_rewrite_infers_the_language_per_file() {
    let dir = files(&[
        ("a.py", "w = q.filter(a, b=1).first()\n"),
        ("a.rb", "w = q.filter(a).first()\n"),
    ]);
    let path = dir.path().to_str().unwrap();
    let out = rwr(&[
        "rewrite",
        "$X.filter(*$A).first()",
        "-r",
        "$X.filter(*$A)[:1]",
        path,
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(read(&dir, "a.py"), "w = q.filter(a, b=1)[:1]\n");
    assert_eq!(read(&dir, "a.rb"), "w = q.filter(a).first()\n");
    assert_eq!(doc["languages"], serde_json::json!(["python"]));
    assert_eq!(doc["not_searched"][0]["lang"], "ruby", "{doc}");
    assert_eq!(doc["not_searched"][0]["files"], 1);

    // Valid in both: both run, each on its own files.
    let both = files(&[("a.py", "puts(1)\n"), ("a.rb", "puts(1)\n")]);
    let p = both.path().to_str().unwrap();
    let out = rwr(&["rewrite", "puts($X)", "-r", "print($X)", p, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        json(&out)["languages"],
        serde_json::json!(["ruby", "python"])
    );
    assert_eq!(read(&both, "a.py"), "print(1)\n");
    assert_eq!(read(&both, "a.rb"), "print(1)\n");
}

/// A rule without `lang:` is Ruby, and never touches a `.py` file even where
/// its pattern parses as Python and matches the code there.
#[test]
fn a_ruby_rule_never_touches_python() {
    let dir = files(&[
        ("rule.yml", "id: r\nmatch: puts($X)\nrewrite: print($X)\n"),
        ("src/a.py", "puts(1)\n"),
        ("src/a.rb", "puts(1)\n"),
    ]);
    let out = rwr(&["rewrite", &arg(&dir, "rule.yml"), &arg(&dir, "src"), "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(read(&dir, "src/a.py"), "puts(1)\n");
    assert_eq!(read(&dir, "src/a.rb"), "print(1)\n");
    assert_eq!(json(&out)["languages"], serde_json::json!(["ruby"]));
}

/// Keys that read Ruby semantics are refused at load for a Python rule, by
/// name, rather than loading and doing nothing.
#[test]
fn ruby_only_keys_are_refused_for_python_rules() {
    let cases = [
        (
            "match: $X.f()\nwhere:\n  $X: { type: Account }\n",
            "`type:`",
        ),
        (
            "match: $X.f()\nscope:\n  inside: Account\n",
            "`scope: inside:`",
        ),
        ("match: $X.f()\nruby: '3.1'\n", "`ruby:`"),
        (
            "match: $X.f()\nwhere:\n  $X: { contains: g() }\n",
            "`contains:`",
        ),
        ("method: 'Account#f'\nrename: g\n", "`method:`"),
        ("match: f()\nrewrite: ''\n", "deletes"),
    ];
    for (body, needle) in cases {
        let rule = format!("lang: python\n{body}");
        let dir = files(&[("rule.yml", &rule), ("a.py", "f()\n")]);
        let out = rwr(&["check", &arg(&dir, "rule.yml"), &arg(&dir, "a.py")]);
        assert_eq!(out.status.code(), Some(3), "{body}: {}", stderr(&out));
        assert!(stderr(&out).contains(needle), "{body}: {}", stderr(&out));
    }
    let mixed = files(&[
        ("rule.yml", "- match: f()\n  lang: python\n- match: f()\n"),
        ("a.py", "f()\n"),
    ]);
    let out = rwr(&["check", &arg(&mixed, "rule.yml"), &arg(&mixed, "a.py")]);
    assert_eq!(out.status.code(), Some(3));
    assert!(stderr(&out).contains("mixes"), "{}", stderr(&out));
}

/// Python fixtures run through the same evaluator, and a fixture another rule
/// rewrote names that rule (D130).
#[test]
fn python_fixtures_pass_fail_and_attribute() {
    let dir = files(&[(
        "rules.yml",
        "- lang: python\n  id: first\n  match: f($X)\n  rewrite: g($X)\n  tests:\n    - input: \"f(1)\\n\"\n      output: \"g(1)\\n\"\n\
         - lang: python\n  id: second\n  match: g($X)\n  rewrite: h($X)\n  tests:\n    - input: \"g(1)\\n\"\n      output: \"h(1)\\n\"\n    - input: \"def broken(:\\n\"\n      unchanged: true\n",
    )]);
    let out = rwr(&["test", &arg(&dir, "rules.yml"), "-j"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["passed"], 1, "{doc}");
    assert_eq!(doc["failed"], 2, "{doc}");
    let cases = doc["cases"].as_array().expect("cases");
    assert_eq!(cases[0]["kind"], "output_mismatch");
    assert_eq!(cases[0]["actual"], "h(1)\n");
    assert_eq!(cases[0]["rewritten_by"][0], "second", "{doc}");
    assert_eq!(cases[1]["outcome"], "pass");
    assert_eq!(cases[2]["kind"], "invalid_python");
}

/// A rewrite whose output would not parse discards the file's whole
/// transformation and refuses, naming the file.
#[test]
fn a_python_rewrite_that_would_not_parse_is_discarded() {
    let source = "c.b\na.b += 1\n";
    let dir = files(&[("a.py", source)]);
    let path = dir.path().to_str().unwrap();
    let out = rwr(&["rewrite", "$O.b", "-r", "$O.c()", path, "-j"]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(stderr(&out).contains("cannot stand"), "{}", stderr(&out));
    assert!(stderr(&out).contains("a.py"), "{}", stderr(&out));
    assert_eq!(
        read(&dir, "a.py"),
        source,
        "nothing written, not even the valid site"
    );
}

/// A multi-line template is indented to where it lands, except inside its
/// triple-quoted string, whose value must not change. A naive re-indenter
/// fails this (`rewrite::tests::reindentation_skips_lines_inside_strings`).
#[test]
fn a_multiline_template_keeps_its_string_value() {
    let dir = files(&[
        (
            "rule.yml",
            "lang: python\nmatch: warn($X)\nrewrite: |\n  log(\n      \"\"\"warning:\n  see docs\n  \"\"\",\n      $X,\n  )\n",
        ),
        (
            "a.py",
            "class Widget:\n    def save(self):\n        if self.dirty:\n            warn(self.name)\n",
        ),
    ]);
    let out = rwr(&["rewrite", &arg(&dir, "rule.yml"), &arg(&dir, "a.py")]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        read(&dir, "a.py"),
        "class Widget:\n    def save(self):\n        if self.dirty:\n            log(\n                \"\"\"warning:\nsee docs\n\"\"\",\n                self.name,\n            )\n"
    );
}

/// Enclosing parentheses stay put and are never doubled; a splice that would
/// bind differently gets exactly one pair.
#[test]
fn python_rewrites_handle_parentheses() {
    let dir = files(&[("a.py", "y = a.add(b) * 2\nz = (a.add(b))\nw = a.add(b)\n")]);
    let path = dir.path().to_str().unwrap();
    let out = rwr(&["rewrite", "$A.add($B)", "-r", "$A + $B", path]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        read(&dir, "a.py"),
        "y = (a + b) * 2\nz = (a + b)\nw = a + b\n"
    );
}

/// `# rwr:ignore` works for Python rules as for Ruby: it accepts a site, a
/// directive accepting nothing is stale, and an unknown id gets a suggestion.
#[test]
fn python_directives_suppress_and_are_audited() {
    let dir = files(&[
        ("rule.yml", HAS_KEY),
        (
            "a.py",
            "# rwr:ignore py/has-key\nx = d.has_key(k)\ny = d.has_key(k)\n# rwr:ignore py/has-key\nz = 1\nw = 2  # rwr:ignore has_key\n",
        ),
    ]);
    let out = rwr(&["check", &arg(&dir, "rule.yml"), &arg(&dir, "a.py"), "-j"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["changed"][0]["sites"], 1, "{doc}");
    assert_eq!(doc["suppressed"][0]["line"], 2, "{doc}");
    assert_eq!(doc["stale_suppressions"][0]["line"], 4, "{doc}");
    assert_eq!(
        doc["unknown_suppressions"][0]["did_you_mean"], "py/has-key",
        "{doc}"
    );
    assert_eq!(doc["not_computed"], serde_json::json!([]));
}

/// A multi-rule Python run scopes and reports in the file's own lines, even
/// after an earlier rule changed the line count: a later rule's site on a
/// changed line is rewritten, one on an unchanged line is not, and every
/// reported line is a line of the file on disk.
#[test]
fn python_multi_rule_runs_use_the_files_own_lines() {
    let rules = [
        (
            "rules/a.yml",
            "lang: python\nid: a1\nmatch: f($X)\nrewrite: g($X)\n",
        ),
        ("rules/b.yml", "lang: python\nid: b2\nmatch: print($X)\n"),
        (
            "rules/c.yml",
            "lang: python\nid: c3\nmatch: sleep($X)\nrewrite: nap($X)\n",
        ),
    ];
    let committed = |base: &str, change: &str| {
        let dir = files(&rules);
        let path = dir.path();
        std::fs::create_dir_all(path.join("src")).expect("mkdir");
        std::fs::write(path.join("src/t.py"), base).expect("write");
        git(path, &["init", "-q", "--initial-branch=main", "."]);
        git(path, &["config", "user.email", "t@e.st"]);
        git(path, &["config", "user.name", "t"]);
        git(path, &["add", "-A"]);
        git(path, &["commit", "-qm", "base"]);
        std::fs::write(path.join("src/t.py"), change).expect("write");
        dir
    };

    // Lines 2 and 6 changed: `sleep(5)` is in scope, `sleep(3)` is not.
    let dir = committed(
        "f(\n    0\n)\nx = 1\nsleep(3)\nsleep(4)\n",
        "f(\n    1\n)\nx = 1\nsleep(3)\nsleep(5)\n",
    );
    let out = run_in(dir.path(), &["rewrite", "rules", "src", "--diff", "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(read(&dir, "src/t.py"), "g(1)\nx = 1\nsleep(3)\nnap(5)\n");

    // Only line 2 changed: `sleep(1)` on line 4 is out of scope.
    let dir = committed(
        "f(\n    0\n)\nsleep(1)\nsleep(2)\n",
        "f(\n    1\n)\nsleep(1)\nsleep(2)\n",
    );
    let out = run_in(dir.path(), &["rewrite", "rules", "src", "--diff", "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(read(&dir, "src/t.py"), "g(1)\nsleep(1)\nsleep(2)\n");
    assert_eq!(json(&out)["wrote_beyond_scope"][0]["line"], 1);

    // Reported lines are the file's.
    let dir = files(&rules);
    std::fs::create_dir_all(dir.path().join("src")).expect("mkdir");
    std::fs::write(
        dir.path().join("src/t.py"),
        "f(\n    1\n)\nprint(2)\nsleep(3)\n",
    )
    .expect("write");
    let out = run_in(dir.path(), &["check", "rules", "src", "-j"]);
    let doc = json(&out);
    assert_eq!(doc["findings"][0]["line"], 4, "{doc}");
    let at = doc["changed"][0]["at"].as_array().expect("at");
    assert_eq!(
        (at[0]["line"].clone(), at[0]["end_line"].clone()),
        (1.into(), 3.into()),
        "{doc}"
    );
    assert_eq!(at[1]["line"], 5, "{doc}");
}

/// A directive keeps its identity across a run's rewrites: a template that
/// writes a comment-bearing capture twice does not make a later directive
/// both accept a finding and report stale.
#[test]
fn python_directives_keep_their_identity_across_rewrites() {
    let dir = files(&[
        (
            "rules/a.yml",
            "lang: python\nid: r1\nmatch: sleep($X)\nrewrite: nap($X)\n",
        ),
        (
            "rules/b.yml",
            "lang: python\nid: r2\nmatch: dup($X)\nrewrite: pair($X, $X)\n",
        ),
        (
            "src/t.py",
            "dup([\n    1,  # rwr:ignore zz -- why\n])\nsleep(1)  # rwr:ignore r1\n",
        ),
    ]);
    let out = run_in(dir.path(), &["check", "rules", "src", "-j"]);
    let doc = json(&out);
    assert_eq!(doc["suppressed"][0]["line"], 4, "{doc}");
    assert_eq!(doc["stale_suppressions"], serde_json::json!([]), "{doc}");
    let unknown = doc["unknown_suppressions"].as_array().expect("unknown");
    assert_eq!(unknown.len(), 1, "{doc}");
    assert_eq!(unknown[0]["line"], 2, "{doc}");
}

// ---------------------------------------------------------------------------
// Python reporting: every file, match and refusal ends the run labelled.
// ---------------------------------------------------------------------------

/// `vendor/` holds vendored code in any language -- a gem checkout can ship
/// `.py` files -- so a Ruby repository's vendored tree stays out of a Python
/// run too. A package named `log` or `tmp` is ordinary Python source.
#[test]
fn python_skips_vendor_but_not_ordinary_package_names() {
    let dir = files(&[
        ("app/a.rb", "puts(1)\n"),
        ("vendor/bundle/gems/pyg/lib/x.py", "puts(1)\n"),
        ("vendor/bundle/gems/pyg/lib/x.rb", "puts(1)\n"),
        ("log/handler.py", "puts(1)\n"),
    ]);
    let path = dir.path().to_str().unwrap();
    let out = rwr(&["check", "puts($X)", "-r", "warn($X)", path, "-j"]);
    let doc = json(&out);
    let changed: Vec<&str> = doc["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["file"].as_str().unwrap())
        .collect();
    assert_eq!(changed.len(), 2, "{doc}");
    assert!(changed.iter().all(|f| !f.contains("vendor")), "{doc}");
    assert!(
        changed.iter().any(|f| f.ends_with("log/handler.py")),
        "{doc}"
    );

    let out = rwr(&[
        "check",
        "puts($X)",
        "-r",
        "warn($X)",
        path,
        "-j",
        "--include-vendored",
    ]);
    assert_eq!(json(&out)["changed"].as_array().unwrap().len(), 4);
}

/// An unparseable `.py` is a Python file that did not parse, in `check` and
/// `rewrite` as in `find`, and stays in `unparsed`.
#[test]
fn an_unparsed_python_file_is_labelled_python() {
    let dir = files(&[("a.py", "def (:\nold(a)\n"), ("b.rb", "old(\n")]);
    let path = dir.path().to_str().unwrap();
    for verb in ["check", "rewrite"] {
        let out = rwr(&[verb, "old($X)", "-r", "new($X)", path]);
        let err = stderr(&out);
        assert!(
            err.contains("1 Python file(s) did not parse"),
            "{verb}: {err}"
        );
        assert!(
            err.contains("1 Ruby file(s) did not parse"),
            "{verb}: {err}"
        );
        let out = rwr(&[verb, "old($X)", "-r", "new($X)", path, "-j"]);
        assert_eq!(json(&out)["unparsed"].as_array().unwrap().len(), 2);
    }
}

/// Every refused file reaches the document, with its line where the refusal
/// names one -- in both languages, under `check` and `rewrite` alike. Only
/// stderr said so, and a script reading `-j` saw a clean partial result.
#[test]
fn a_refusal_is_in_the_json_document() {
    let dir = files(&[
        ("report.py", "log_warn(\n    \"no rows\"  # nothing\n)\n"),
        ("ok.py", "log_warn(\"x\")\n"),
    ]);
    let path = dir.path().to_str().unwrap();
    for verb in ["check", "rewrite"] {
        let out = rwr(&[verb, "log_warn($M)", "-r", "logger.warning($M)", path, "-j"]);
        assert_eq!(out.status.code(), Some(5), "{verb}: {}", stderr(&out));
        let doc = json(&out);
        let refused = doc["refused"].as_array().expect("refused is an array");
        assert_eq!(refused.len(), 1, "{verb}: {doc}");
        assert!(refused[0]["file"].as_str().unwrap().ends_with("report.py"));
        assert_eq!(refused[0]["line"], 2, "{verb}: {doc}");
        assert!(
            refused[0]["reason"].as_str().unwrap().contains("comment"),
            "{verb}: {doc}"
        );
    }

    // Ruby has the same account, and a refusal with no place carries no line.
    let dir = fixture("PERMS = [:zebra, :apple]\n");
    std::fs::write(
        dir.path().join("r.yml"),
        "match: $C = [*$ITEMS]\nwhere:\n  $C: { is: constant }\nrewrite: $C = [*$ITEMS.srot]\n",
    )
    .expect("write");
    let out = rwr(&[
        "check",
        dir.path().join("r.yml").to_str().unwrap(),
        dir.path().join("fixture.rb").to_str().unwrap(),
        "-J",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["refused"].as_array().unwrap().len(), 1, "{doc}");
    assert!(doc["refused"][0].get("line").is_none(), "{doc}");
    assert!(
        doc["refused"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("srot"),
        "{doc}"
    );
}

/// A rename refused whole still answers `-j` with a document naming every
/// file it could not take, and writes nothing.
#[test]
fn a_whole_rename_refusal_is_in_the_json_document() {
    let dir = tempfile::tempdir().expect("temp dir");
    let def =
        "class Widget\n  def tint(text, color, mode: nil)\n    [text, color, mode]\n  end\nend\n";
    let call = "w = Widget.new\nw.tint('a', 'b')\n";
    std::fs::write(dir.path().join("a_call.rb"), call).expect("write");
    std::fs::write(dir.path().join("z_def.rb"), def).expect("write");
    for verb in ["check", "rewrite"] {
        let out = Command::new(env!("CARGO_BIN_EXE_rwr"))
            .args([verb, "Widget#tint", "-r", "color", ".", "-j"])
            .current_dir(dir.path())
            .output()
            .expect("binary runs");
        assert_eq!(out.status.code(), Some(5), "{verb}: {}", stderr(&out));
        let doc = json(&out);
        assert_eq!(doc["changed"], serde_json::json!([]), "{verb}: {doc}");
        assert_eq!(doc["refused"].as_array().unwrap().len(), 1, "{verb}: {doc}");
        assert!(
            doc["refused"][0]["file"]
                .as_str()
                .unwrap()
                .ends_with("z_def.rb"),
            "{verb}: {doc}"
        );
        assert_eq!(read(&dir, "a_call.rb"), call, "{verb} wrote nothing");
    }
}

const RETURN_NIL: &str = "id: r/return-nil\nmatch: return nil\nrewrite: return\n";

/// A rule set with no rule for a language whose files are in scope says so,
/// and a run that searched nothing at all is not a clean run: exit 3, with
/// the files it did not search named in text and JSON (D133's rule).
#[test]
fn a_rule_set_that_searches_nothing_in_scope_says_so() {
    let dir = files(&[
        ("rb.yml", RETURN_NIL),
        ("py.yml", HAS_KEY),
        ("app/legacy.py", "x = d.has_key(k)\n"),
        ("lib/w.rb", "def a\n  return nil\nend\n"),
    ]);
    // Ruby rules over a Python file named explicitly, and over a Python-only directory.
    for target in ["app/legacy.py", "app"] {
        for verb in ["check", "rewrite"] {
            let out = rwr(&[verb, &arg(&dir, "rb.yml"), &arg(&dir, target)]);
            assert_eq!(out.status.code(), Some(3), "{verb} {target}");
            let err = stderr(&out);
            assert!(err.contains("1 Python file(s) not searched"), "{err}");
            assert!(err.contains("nothing in scope was searched"), "{err}");

            let out = rwr(&[verb, &arg(&dir, "rb.yml"), &arg(&dir, target), "-j"]);
            assert_eq!(out.status.code(), Some(3), "{verb} {target}");
            let doc = json(&out);
            assert_eq!(doc["languages"], serde_json::json!([]), "{doc}");
            assert_eq!(doc["not_searched"][0]["lang"], "python", "{doc}");
            assert_eq!(doc["not_searched"][0]["files"], 1, "{doc}");
        }
    }
    assert_eq!(read(&dir, "app/legacy.py"), "x = d.has_key(k)\n");

    // And the mirror: a Python rule over Ruby only.
    let out = rwr(&["check", &arg(&dir, "py.yml"), &arg(&dir, "lib"), "-j"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert_eq!(json(&out)["not_searched"][0]["lang"], "ruby");

    // No files at all is a search of nothing, not a refusal -- `--diff` with
    // nothing changed lands here.
    std::fs::create_dir_all(dir.path().join("empty")).expect("mkdir");
    for rule in ["rb.yml", "py.yml"] {
        let out = rwr(&["check", &arg(&dir, rule), &arg(&dir, "empty")]);
        assert_eq!(out.status.code(), Some(0), "{rule}: {}", stderr(&out));
    }

    // A mixed tree searches Ruby and names the Python file it did not.
    let out = rwr(&[
        "check",
        &arg(&dir, "rb.yml"),
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["languages"], serde_json::json!(["ruby"]), "{doc}");
    assert_eq!(doc["not_searched"][0]["lang"], "python", "{doc}");
}

/// A method designator names a Ruby method. Over Python files only it has
/// searched nothing, and all three verbs say so the same way.
#[test]
fn a_designator_over_python_only_searches_nothing_under_every_verb() {
    let dir = files(&[("m.py", "x = Account.objects.all()\n")]);
    let path = dir.path().to_str().unwrap();
    for args in [
        vec!["find", "Account#objects", path],
        vec!["check", "Account#objects", "-r", "manager", path],
        vec!["rewrite", "Account#objects", "-r", "manager", path],
    ] {
        let out = rwr(&args);
        assert_eq!(out.status.code(), Some(3), "{args:?}: {}", stderr(&out));
        assert!(stderr(&out).contains("1 Python file(s) not searched"));
    }
    assert_eq!(read(&dir, "m.py"), "x = Account.objects.all()\n");
    // `--lang ruby` puts the Python file out of scope: a search of no files.
    let out = rwr(&["find", "Account#objects", path, "--lang", "ruby"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(!stderr(&out).contains("not searched"), "{}", stderr(&out));
}

/// In a mixed tree, an inline run whose Python template rwr refuses -- valid
/// Python it will not write, like a deletion -- leaves every Python site it
/// matches unchanged. Each such file is refused, as a declined file is, and
/// the run exits 5 with the Ruby half done. With no Python site, nothing was
/// declined. A pattern Python cannot match at all is counted under
/// `not_searched`, as `find` counts it (D133), and leaves the exit alone.
#[test]
fn a_refused_python_half_reaches_the_exit_code() {
    let dir = files(&[
        ("a.rb", "sleep(1)\nx = 1\n"),
        ("b.py", "sleep(1)\nx = 1\n"),
        ("c.py", "x = 2\n"),
    ]);
    let path = dir.path().to_str().unwrap();

    let out = rwr(&["check", "sleep($X)", "-d", path, "-j"]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["changed"].as_array().unwrap().len(), 1, "{doc}");
    assert_eq!(doc["refused"].as_array().unwrap().len(), 1, "{doc}");
    assert!(
        doc["refused"][0]["file"]
            .as_str()
            .unwrap()
            .ends_with("b.py")
    );
    assert_eq!(doc["refused"][0]["line"], 1, "{doc}");
    let reason = doc["refused"][0]["reason"].as_str().unwrap();
    assert!(
        reason.contains("delet") && !reason.contains("not a rule"),
        "{reason}"
    );

    let out = rwr(&["rewrite", "sleep($X)", "-d", path]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(stderr(&out).contains("refused"), "{}", stderr(&out));
    assert_eq!(read(&dir, "a.rb"), "x = 1\n");
    assert_eq!(read(&dir, "b.py"), "sleep(1)\nx = 1\n");

    // No Python site left behind: nothing was declined.
    std::fs::write(dir.path().join("a.rb"), "sleep(1)\nx = 1\n").expect("write");
    let out = rwr(&[
        "check",
        "sleep($X)",
        "-d",
        &arg(&dir, "a.rb"),
        &arg(&dir, "c.py"),
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));

    // A pattern Python cannot match -- a placeholder in an `import` -- is
    // counted, with a reason that names the construct, and the verb's own exit.
    let out = rwr(&["check", "import $M", "-r", "import [$M]", path, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["not_searched"][0]["lang"], "python", "{doc}");
    let reason = doc["not_searched"][0]["reason"].as_str().unwrap();
    assert!(
        reason.contains("`import` statement") && !reason.contains("not a rule"),
        "{reason}"
    );
}

/// Refused with nothing else to run, the run is a pattern error that names
/// the construct, not "rule is not a rule".
#[test]
fn an_inline_python_refusal_names_the_construct() {
    let dir = files(&[("b.py", "import os\n")]);
    let out = rwr(&[
        "rewrite",
        "import $M",
        "-r",
        "x",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("`import` statement"), "{err}");
    assert!(!err.contains("not a rule"), "{err}");
}

/// Each message names the thing that is wrong: a bad template is not a bad
/// pattern, and a pattern with no template is not an unknown rule name.
#[test]
fn messages_name_what_is_wrong() {
    let dir = fixture("x.blank?\n");
    let path = dir.path().to_str().unwrap();

    let out = rwr(&["check", "$X.blank?", "-r", "def", path]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("template is not valid Ruby"), "{err}");
    assert!(!err.contains("pattern is not valid"), "{err}");

    for verb in ["check", "rewrite"] {
        let out = rwr(&[verb, "log_warn($M)", path]);
        assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
        let err = stderr(&out);
        assert!(err.contains("-r"), "{verb}: {err}");
        assert!(!err.contains("no such file"), "{verb}: {err}");
    }
    // A name that could be a rule still gets the list of built-ins.
    let out = rwr(&["check", "style/no-such-rule", path]);
    assert!(stderr(&out).contains("try one of"), "{}", stderr(&out));

    let out = rwr(&["--help"]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Python"),
        "the summary names both languages"
    );
}

/// An unknown key in a `lang: python` rule lists the keys Python takes,
/// not the Ruby-only ones it would refuse.
#[test]
fn an_unknown_key_in_a_python_rule_lists_pythons_keys() {
    let dir = files(&[("typo.yml", "lang: python\nmach: f($X)\n")]);
    let out = rwr(&[
        "check",
        &arg(&dir, "typo.yml"),
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("mach"), "{err}");
    assert!(
        err.contains("match") && err.contains("`scope`") && !err.contains("`ruby`"),
        "{err}"
    );
}

/// `rwr test -j` answers in JSON even when it stops before any case runs.
#[test]
fn rwr_test_json_reports_a_load_error_as_json() {
    let dir = files(&[(
        "bad.yml",
        "lang: python\nmatch: f($X)\nrewrite: ''\ntests:\n  - input: f(1)\n    output: ''\n",
    )]);
    let out = rwr(&["test", &arg(&dir, "bad.yml"), "-j"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let doc = json(&out);
    assert!(
        doc["error"].as_str().is_some_and(|e| !e.is_empty()),
        "{doc}"
    );
    assert_eq!(doc["passed"], 0, "{doc}");
}

/// A multi-line match is reported on one line, and a comment inside it is
/// left out rather than joined over the code after it: `f("x"  # note)` reads
/// as code whose closing paren is commented out. Both languages, and a
/// finding's text as well as `find`'s.
#[test]
fn a_multi_line_match_text_drops_its_comments() {
    let dir = files(&[
        ("report.py", "log_warn(\n    \"no rows\"  # nothing\n)\n"),
        ("report.rb", "log_warn(\n  \"no rows\" # nothing\n)\n"),
        ("lint.yml", "id: r/warn\nmatch: log_warn($M)\n"),
    ]);
    let out = rwr(&["find", "log_warn($M)", dir.path().to_str().unwrap(), "-j"]);
    let doc = json(&out);
    let texts: Vec<&str> = doc["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["log_warn(\"no rows\")"; 2], "{doc}");

    let out = rwr(&[
        "check",
        &arg(&dir, "lint.yml"),
        &arg(&dir, "report.rb"),
        "-j",
    ]);
    assert_eq!(json(&out)["findings"][0]["text"], "log_warn(\"no rows\")");
}

// ------------------------------------------- Python templates and comments

/// A template's trailing comment would comment out the code after every
/// site on its line. Refused, rule file or inline, and nothing is written.
#[test]
fn a_python_template_with_a_trailing_comment_is_refused() {
    let src = "resp = old_fetch(url).json()\n\
               old_fetch(url)[0] = 1\n\
               if ok: old_fetch(url); cleanup()\n\
               x = old_fetch(url) if c else d\n";
    let dir = files(&[
        ("t.py", src),
        (
            "mig.yml",
            "lang: python\nid: mig/fetch\nmatch: old_fetch($U)\n\
             rewrite: \"http.get($U)  # TODO: check\"\n",
        ),
    ]);
    let out = rwr(&["rewrite", &arg(&dir, "mig.yml"), &arg(&dir, "t.py")]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("comment"), "{}", stderr(&out));
    assert_eq!(read(&dir, "t.py"), src);

    // In a mixed tree Ruby refuses the same template at load, so the
    // argument is wrong in every language.
    std::fs::write(dir.path().join("a.rb"), "x = 1\n").expect("write");
    let out = rwr(&[
        "rewrite",
        "old_fetch($U)",
        "-r",
        "http.get($U)  # TODO: check",
        &arg(&dir, "t.py"),
        &arg(&dir, "a.rb"),
    ]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("comment"), "{}", stderr(&out));
    assert_eq!(read(&dir, "t.py"), src);
}

/// A later rule's refusal names the line in the file, not in the text an
/// earlier rule rewrote: the first rule here folds three lines into one.
#[test]
fn a_python_refusal_after_an_earlier_rewrite_names_the_files_line() {
    let dir = files(&[
        (
            "rules/a.yml",
            "lang: python\nid: a1\nmatch: f($X)\nrewrite: g($X)\n",
        ),
        (
            "rules/b.yml",
            "lang: python\nid: b2\nmatch: old($X)\nrewrite: new($X)\n",
        ),
        ("src/t.py", "f(\n    1\n)\nx = 1\nold(a  # c\n)\n"),
    ]);
    let out = rwr(&["check", &arg(&dir, "rules"), &arg(&dir, "src"), "-j"]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["refused"][0]["line"], 5, "{doc}");
    assert!(
        doc["refused"][0]["reason"]
            .as_str()
            .is_some_and(|r| r.starts_with("line 5:8:")),
        "{doc}"
    );
}

/// A Python finding that spans lines reads as its code, with an inner comment
/// left out, as a Python `find` match does.
#[test]
fn a_python_finding_text_drops_its_comments() {
    let dir = files(&[
        ("report.py", "log_warn(\n    \"no rows\"  # nothing\n)\n"),
        (
            "lint.yml",
            "lang: python\nid: r/warn\nmatch: log_warn($M)\n",
        ),
    ]);
    let out = rwr(&[
        "check",
        &arg(&dir, "lint.yml"),
        &arg(&dir, "report.py"),
        "-j",
    ]);
    assert_eq!(json(&out)["findings"][0]["text"], "log_warn(\"no rows\")");
}

/// A Ruby refusal that knows its place carries `line`, wherever its sentence
/// happens to name it.
#[test]
fn a_ruby_refusal_with_a_place_carries_its_line() {
    let dir = files(&[("widget.rb", "x = 1\ndef fetch(a # why\n)\n  1\nend\n")]);
    let out = rwr(&[
        "rewrite",
        "def fetch($A) = _",
        "-r",
        "def fetch = _",
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["refused"][0]["line"], 2, "{doc}");
    assert!(
        doc["refused"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("comment"),
        "{doc}"
    );
}

/// Rails' `tmp/` and `log/` are the repository's own, at its root. A source
/// directory that happens to be named `log` deeper down is searched, from
/// the root or from beside it.
#[test]
fn only_the_repository_roots_tmp_and_log_are_skipped() {
    let dir = files(&[
        ("app/widget.rb", "f(1)\n"),
        ("log/development.rb", "f(2)\n"),
        ("tmp/cache/x.rb", "f(3)\n"),
        ("lib/nodes/log/write.rb", "f(4)\n"),
        ("lib/nodes/tmp/scratch.rb", "f(5)\n"),
    ]);
    git(dir.path(), &["init", "-q", "."]);
    let count = |root: &str| {
        json(&rwr(&["find", "f($X)", root, "-j"]))["matches"]
            .as_array()
            .map(Vec::len)
    };
    assert_eq!(count(dir.path().to_str().unwrap()), Some(3));
    assert_eq!(count(&arg(&dir, "lib/nodes")), Some(2));
    // A directory named on the command line is searched, as it always was.
    assert_eq!(count(&arg(&dir, "tmp")), Some(1));
}

/// Under `--diff`, a rule set's language with no changed file had nothing to
/// search, which is not searching nothing: a Ruby pack on a Python-only change
/// (and the mirror) exits clean, still naming the files it did not search. A
/// pack for a language the tree does not hold at all is still exit 3.
#[test]
fn a_diff_that_misses_a_packs_language_is_not_searching_nothing() {
    let dir = files(&[
        ("app/a.py", "x = 1\n"),
        ("app/b.rb", "x = 1\n"),
        ("rb.yml", "id: r/old\nmatch: old($X)\n"),
        ("py.yml", "lang: python\nid: p/old\nmatch: old($X)\n"),
    ]);
    let path = dir.path();
    git(path, &["init", "-q", "--initial-branch=main", "."]);
    git(path, &["config", "user.email", "t@e.st"]);
    git(path, &["config", "user.name", "t"]);
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "base"]);
    let app = arg(&dir, "app");
    let run = |rules: &str| rwr(&["check", &arg(&dir, rules), &app, "--diff", "-j"]);

    std::fs::write(path.join("app/a.py"), "x = 2\n").expect("write");
    let out = run("rb.yml");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(json(&out)["not_searched"][0]["lang"], "python");

    git(path, &["checkout", "-q", "--", "."]);
    std::fs::write(path.join("app/b.rb"), "x = 2\n").expect("write");
    let out = run("py.yml");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(json(&out)["not_searched"][0]["lang"], "ruby");

    // No Ruby anywhere: the pack can never search this tree.
    git(path, &["rm", "-qf", "app/b.rb"]);
    git(path, &["commit", "-qm", "no ruby"]);
    std::fs::write(path.join("app/a.py"), "x = 3\n").expect("write");
    let out = run("rb.yml");
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
}

/// A template that is Ruby but not Python declines every Python site the
/// pattern matches, as a deletion does: the Ruby half is written, and each
/// matched Python file is refused rather than counted as not searched.
#[test]
fn a_ruby_only_template_refuses_the_python_sites_it_matches() {
    let dir = files(&[("a.rb", "f(1)\n"), ("b.py", "f(1)\n")]);
    let out = rwr(&[
        "rewrite",
        "f($X)",
        "-r",
        "g($X) if $X",
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(read(&dir, "a.rb"), "g(1) if 1\n");
    assert_eq!(read(&dir, "b.py"), "f(1)\n");
    assert_eq!(doc["refused"][0]["line"], 1, "{doc}");
    assert!(
        doc["refused"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("not valid Python"),
        "{doc}"
    );
    assert_eq!(doc["not_searched"].as_array().map(Vec::len), Some(0));
}

/// An inline Ruby rule has no name, so its refusal is the reason alone, as
/// Python's is -- not "rule is not a rule".
#[test]
fn an_inline_ruby_template_error_names_no_rule() {
    let dir = files(&[("a.rb", "f(1)\n"), ("b.py", "f(1)\n")]);
    let out = rwr(&[
        "check",
        "f($X)",
        "-r",
        "g($Y)",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let err = stderr(&out);
    assert_eq!(err.matches("$Y").count(), 1, "said once: {err}");
    assert!(!err.contains("not a rule"), "{err}");
}

// ------------------------------------------------------------ ERB's account

/// A temp git repository holding `entries`, committed on `main`.
fn committed(entries: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = files(entries);
    let path = dir.path();
    git(path, &["init", "-q", "--initial-branch=main", "."]);
    git(path, &["config", "user.email", "t@e.st"]);
    git(path, &["config", "user.name", "t"]);
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "base"]);
    dir
}

/// A template is scoped by `--diff`/`--since` as a `.rb` file is: an
/// untouched template is out of scope, and in a touched one only the sites on
/// changed lines are.
#[test]
fn a_diff_scopes_templates_by_line() {
    let dir = committed(&[
        ("untouched.html.erb", "<p><%= foo(1) %></p>\n"),
        ("touched.html.erb", "<p><%= foo(1) %></p>\n<p>hi</p>\n"),
    ]);
    std::fs::write(
        dir.path().join("touched.html.erb"),
        "<p><%= foo(1) %></p>\n<p>hi</p>\n<p><%= foo(2) %></p>\n",
    )
    .expect("write");
    git(dir.path(), &["checkout", "-qb", "work"]);
    git(dir.path(), &["commit", "-qam", "work"]);

    for scope in [&["--diff", "--since", "main"][..], &["--since", "main"]] {
        let mut args = vec!["check", "foo($A)", "-r", "bar($A)", "-j"];
        args.extend_from_slice(scope);
        args.push(dir.path().to_str().unwrap());
        let out = rwr(&args);
        assert_eq!(out.status.code(), Some(1), "{scope:?}: {}", stderr(&out));
        let doc = json(&out);
        let changed = doc["changed"].as_array().expect("changed");
        assert_eq!(changed.len(), 1, "{scope:?}: {doc}");
        assert!(
            changed[0]["file"]
                .as_str()
                .unwrap()
                .ends_with("touched.html.erb")
        );
        assert_eq!(changed[0]["sites"], 1, "only the added site: {doc}");
    }

    let out = rwr(&[
        "rewrite",
        "foo($A)",
        "-r",
        "bar($A)",
        "--since",
        "main",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(read(&dir, "untouched.html.erb"), "<p><%= foo(1) %></p>\n");
    assert_eq!(
        read(&dir, "touched.html.erb"),
        "<p><%= foo(1) %></p>\n<p>hi</p>\n<p><%= bar(2) %></p>\n"
    );
}

/// A template site written past the lines the diff named is disclosed, in the
/// template's own lines.
#[test]
fn a_template_write_past_the_diff_is_disclosed() {
    let dir = committed(&[("page.html.erb", "<p>hi</p>\n<%= foo(\n  1) %>\n")]);
    std::fs::write(
        dir.path().join("page.html.erb"),
        "<p>hi</p>\n<%= foo(\n  2) %>\n",
    )
    .expect("write");
    let out = rwr(&[
        "check",
        "foo($A)",
        "-r",
        "bar",
        "--diff",
        "-j",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    let widened = doc["wrote_beyond_scope"].as_array().expect("disclosed");
    assert_eq!(widened.len(), 1, "{doc}");
    assert!(
        widened[0]["file"]
            .as_str()
            .unwrap()
            .ends_with("page.html.erb")
    );
    assert_eq!(widened[0]["line"], 2, "{doc}");
    assert_eq!(widened[0]["last"], 3, "{doc}");
}

/// A template's refusal is a sentence about the template, at the template's
/// own line -- not a dump of the stitched Ruby's position.
#[test]
fn a_template_refusal_names_the_template_line() {
    let dir = files(&[(
        "page.html.erb",
        "<p>hi</p>\n<%= x %>\n<p>\n  <%= foo(b: 1, a: 2) %>\n</p>\n",
    )]);
    let out = rwr(&[
        "check",
        "foo(a: $A, b: $B)",
        "-r",
        "foo(b: $B, a: $A)",
        "-j",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    let refused = &doc["refused"][0];
    assert!(refused["file"].as_str().unwrap().ends_with("page.html.erb"));
    assert_eq!(refused["line"], 4, "{doc}");
    let reason = refused["reason"].as_str().unwrap();
    assert!(
        !reason.contains('{') && !reason.contains("Position"),
        "{reason}"
    );
    assert!(reason.contains("line 4:7"), "{reason}");
}

/// The method a template is read inside is not the template's own code: a
/// `def` pattern finds the `.rb` definitions and nothing in a view.
#[test]
fn a_def_pattern_does_not_match_a_template() {
    let dir = files(&[
        ("app/views/a.html.erb", "<%= foo %>\n"),
        ("app/views/b.html.erb", "<p>hi</p>\n"),
        ("app/a.rb", "def m\n  foo\nend\n"),
        ("app/e.rb", "def e; end\n"),
        ("r/d.yml", "id: d1\nmatch: def $M; $B; end\n"),
    ]);
    let root = dir.path().to_str().unwrap();
    let rules = dir.path().join("r");
    let out = rwr(&["check", rules.to_str().unwrap(), root, "-j"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["refused"].as_array().map(Vec::len), Some(0), "{doc}");
    let findings = doc["findings"].as_array().expect("findings");
    assert_eq!(findings.len(), 2, "{doc}");
    assert!(
        findings
            .iter()
            .all(|f| f["file"].as_str().unwrap().ends_with(".rb")),
        "{doc}"
    );

    let out = rwr(&["check", "def $M; end", "-r", "nil", root, "-j"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["refused"].as_array().map(Vec::len), Some(0), "{doc}");
    assert_eq!(doc["changed"].as_array().map(Vec::len), Some(1), "{doc}");
}

/// A match inside a rewritten template range waits for a rerun, and says so
/// with exit 4, as it does in a `.rb` file.
#[test]
fn a_deferred_template_match_asks_for_a_rerun() {
    let dir = files(&[("a.html.erb", "<%= foo(foo(1)) %>\n")]);
    let out = rwr(&[
        "rewrite",
        "foo($X)",
        "-r",
        "[$X, 2]",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(4), "{}", stderr(&out));
    assert!(stderr(&out).contains("rerun"), "{}", stderr(&out));
    assert_eq!(read(&dir, "a.html.erb"), "<%= [foo(1), 2] %>\n");
}

/// A template's `changed` entry names the rules that wrote it, as a `.rb`
/// entry does, and the per-rule tally counts it.
#[test]
fn a_template_change_names_its_rules() {
    let dir = files(&[
        (
            "a.html.erb",
            "<%= foo(1) %>\n<%= baz(2) %>\n<%= baz(3) %>\n",
        ),
        ("r/a.yml", "id: a1\nmatch: foo($X)\nrewrite: bar($X)\n"),
        ("r/b.yml", "id: b2\nmatch: baz($X)\nrewrite: qux($X)\n"),
    ]);
    let rules = dir.path().join("r");
    let template = dir.path().join("a.html.erb");
    let args = ["check", rules.to_str().unwrap(), template.to_str().unwrap()];
    let out = rwr(&[&args[..], &["-j"]].concat());
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(
        doc["changed"][0]["rules"],
        serde_json::json!([{"rule": "a1", "sites": 1}, {"rule": "b2", "sites": 2}]),
        "{doc}"
    );

    let out = rwr(&args);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("b2  2 site(s)"), "{text}");
}

/// A rule after one that rewrote a template scopes, reports and refuses in the
/// template's own lines, not the rewritten text's.
#[test]
fn a_later_rule_works_in_the_templates_own_lines() {
    let rule = |id: &str, body: &str| (format!("r/{id}.yml"), format!("id: {id}\n{body}"));
    let delete = rule("a1", "match: debug($X)\nrewrite: nil\n");

    // Scope: line 6 changed, and the shrinking first rule must not hide it.
    let swap = rule("b2", "match: puts($X)\nrewrite: warn($X)\n");
    let dir = committed(&[
        (&delete.0, &delete.1),
        (&swap.0, &swap.1),
        (
            "a.html.erb",
            "<%= debug(\n  1\n) %>\n<p>x</p>\n<p>y</p>\n<%= puts(2) %>\n",
        ),
    ]);
    std::fs::write(
        dir.path().join("a.html.erb"),
        "<%= debug(\n  2\n) %>\n<p>x</p>\n<p>y</p>\n<%= puts(3) %>\n",
    )
    .expect("write");
    let rules = dir.path().join("r");
    let out = rwr(&[
        "check",
        rules.to_str().unwrap(),
        dir.path().to_str().unwrap(),
        "--diff",
        "-j",
    ]);
    let doc = json(&out);
    assert_eq!(doc["changed"][0]["sites"], 2, "{doc}");

    // A finding after the rewrite, at the template's line and byte.
    let flag = rule("b2", "match: puts($X)\n");
    let template = "<%= debug(\n  1\n) %>\n<p>x</p>\n<%= puts(2) %>\n";
    let dir = files(&[
        (&delete.0, &delete.1),
        (&flag.0, &flag.1),
        ("a.html.erb", template),
    ]);
    let rules = dir.path().join("r");
    let out = rwr(&[
        "check",
        rules.to_str().unwrap(),
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    let doc = json(&out);
    let finding = &doc["findings"][0];
    assert_eq!(finding["line"], 5, "{doc}");
    assert_eq!(finding["col"], 5, "{doc}");
    assert_eq!(
        finding["byte_start"],
        template.find("puts").unwrap(),
        "{doc}"
    );

    // A refusal after the rewrite, at the template's line.
    let splat = rule("c3", "match: f($A)\nrewrite: x($A + 1)\n");
    let dir = files(&[
        (&delete.0, &delete.1),
        (&splat.0, &splat.1),
        (
            "a.html.erb",
            "<%= debug(\n  1\n) %>\n<p>x</p>\n<%= f(**h) %>\n",
        ),
    ]);
    let rules = dir.path().join("r");
    let out = rwr(&[
        "check",
        rules.to_str().unwrap(),
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["refused"][0]["line"], 5, "{doc}");
    let reason = doc["refused"][0]["reason"].as_str().unwrap();
    assert!(reason.contains("line 5:"), "{reason}");

    // A candidate declined after the rewrite, at the template's line.
    let only = rule("d4", "match: foo($A)\nwhere:\n  $A: { value: [1] }\n");
    let dir = files(&[
        (&delete.0, &delete.1),
        (&only.0, &only.1),
        (
            "a.html.erb",
            "<%= debug(\n  1\n) %>\n<p>x</p>\n<%= foo(2) %>\n",
        ),
    ]);
    let rules = dir.path().join("r");
    let out = rwr(&[
        "check",
        rules.to_str().unwrap(),
        dir.path().to_str().unwrap(),
        "-e",
        "-j",
    ]);
    let doc = json(&out);
    assert_eq!(doc["rejections"][0]["line"], 5, "{doc}");
}

/// A site a rename rewrote in a template is not also residue, as in `.rb`.
#[test]
fn a_renamed_template_site_is_not_residue() {
    let dir = files(&[
        (
            "app/models/account.rb",
            "class Account\n  def display_name\n    \"x\"\n  end\nend\n",
        ),
        (
            "app/views/a.html.erb",
            "<%= Account.new.display_name %>\n<%= Account.new&.display_name %>\n",
        ),
    ]);
    let out = rwr(&[
        "check",
        "Account#display_name",
        "-r",
        "full_name",
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    let view = doc["changed"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["file"].as_str().unwrap().ends_with("a.html.erb"))
        .cloned();
    assert_eq!(view.map(|c| c["sites"].clone()), Some(2.into()), "{doc}");
    assert_eq!(doc["residue"].as_array().map(Vec::len), Some(0), "{doc}");

    // Nor is a site a directive accepted, though it blocks the rename.
    std::fs::write(
        dir.path().join("app/views/a.html.erb"),
        "<%# rwr:ignore Account#display_name %>\n<%= Account.new.display_name %>\n",
    )
    .expect("write");
    let out = rwr(&[
        "check",
        "Account#display_name",
        "-r",
        "full_name",
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["residue"].as_array().map(Vec::len), Some(0), "{doc}");
}

/// A site a rule rewrote is accounted for though its output keeps the name,
/// in a template as in a `.rb` file.
#[test]
fn a_rewritten_template_site_that_keeps_its_name_is_not_residue() {
    let dir = files(&[
        (
            "rules/a-wrap.yml",
            "match: 'helper($A)'\nrewrite: |-\n  helper(\n    $A,\n    extra\n  )\n",
        ),
        // A rename, so the set claims completeness and residue is reported.
        (
            "rules/b-def.yml",
            "match: 'def label; $B; end'\nrewrite: 'def title; $B; end'\n",
        ),
        (
            "app/a.html.erb",
            "<%= helper(1) %>\n<% def label; 1; end %>\n<%= label %> <%= helper(2) %>\n",
        ),
    ]);
    let rules = dir.path().join("rules");
    let app = dir.path().join("app");
    let out = rwr(&[
        "check",
        rules.to_str().unwrap(),
        app.to_str().unwrap(),
        "-j",
    ]);
    let doc = json(&out);
    let residue: Vec<_> = doc["residue"]
        .as_array()
        .expect("residue")
        .iter()
        .map(|r| (r["rule"].clone(), r["line"].clone(), r["col"].clone()))
        .collect();
    assert_eq!(residue, vec![("b-def".into(), 3.into(), 5.into())], "{doc}");
}

/// A rewrite whose text holds `%>` would end its ERB tag early; the template
/// is refused and keeps its bytes rather than written broken.
#[test]
fn a_rewrite_writing_tag_syntax_refuses_the_template() {
    let original = "<p><%= foo(1) %></p>\n";
    let dir = files(&[("a.html.erb", original)]);
    let out = rwr(&[
        "rewrite",
        "foo($X)",
        "-r",
        "bar($X, \"%>\")",
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    let refused = doc["refused"].as_array().expect("refused");
    assert_eq!(refused.len(), 1, "{doc}");
    assert!(refused[0]["file"].as_str().unwrap().ends_with("a.html.erb"));
    assert_eq!(read(&dir, "a.html.erb"), original);
}

/// A tag whose Ruby ends in a comment comments out the rest of its compiled
/// line in Erubi, unless the tag stands alone on its line; such a template is
/// not read, rather than read as live code Rails never runs.
#[test]
fn a_tag_ending_in_a_comment_mid_line_is_not_read() {
    let after_comment = "<%-# c %><%= widget.size %></p>\n";
    let not_alone = "<p><% # c %>\n<%= widget.size %>\n";
    let dir = files(&[
        ("a.html.erb", after_comment),
        ("b.html.erb", not_alone),
        ("c.html.erb", "  <%-# c %>\n<%= widget.size %>\n"),
    ]);
    let out = rwr(&[
        "rewrite",
        "$X.size",
        "-r",
        "$X.count",
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    let doc = json(&out);
    assert_eq!(doc["templates_skipped"], 2, "{doc}");
    assert_eq!(read(&dir, "a.html.erb"), after_comment);
    assert_eq!(read(&dir, "b.html.erb"), not_alone);
    assert_eq!(
        read(&dir, "c.html.erb"),
        "  <%-# c %>\n<%= widget.count %>\n"
    );
}

/// Deleting a tag's only statement empties the tag; the newline that ends the
/// statement in the stitched Ruby is no template text.
#[test]
fn delete_empties_a_one_statement_tag() {
    let dir = files(&[
        ("a.html.erb", "<% debug(1) %>\n<%= y %>\n"),
        ("b.html.erb", "<%= y %>\n<% debug(2) %>\n"),
    ]);
    let out = rwr(&["rewrite", "debug($A)", "-d", dir.path().to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(read(&dir, "a.html.erb"), "<%  %>\n<%= y %>\n");
    assert_eq!(read(&dir, "b.html.erb"), "<%= y %>\n<%  %>\n");
}

/// A rewrite that changes its tag's indicator is refused at the template line
/// it lands on, for what it did rather than for a `%>` it never wrote.
#[test]
fn a_rewrite_changing_its_tag_is_refused_at_its_line() {
    let original = "<p>\n<%foo(1)%></p>\n";
    let dir = files(&[("a.html.erb", original)]);
    let out = rwr(&[
        "rewrite",
        "foo($A)",
        "--replace=-foo($A)",
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    let refused = &doc["refused"][0];
    assert_eq!(refused["line"], 2, "{doc}");
    let reason = refused["reason"].as_str().unwrap();
    assert!(reason.contains("line 2:"), "{reason}");
    assert!(!reason.contains("%>"), "{reason}");
    assert_eq!(read(&dir, "a.html.erb"), original);
}

/// A tag takes one indicator, as Erubi does: `<%=-x%>` outputs `-x`, and a `=`
/// before `%>` is no Ruby.
#[test]
fn a_tag_takes_one_indicator() {
    // `-widget.price` binds tighter than `+`, so the edit needs parentheses
    // here, as it does in a `.rb` file.
    let original = "<p><%=-widget.price%></p>\n";
    let dir = files(&[("a.html.erb", original)]);
    let path = dir.path().to_str().unwrap();
    let out = rwr(&["rewrite", "$X.price", "-r", "$X.cost + 1", path, "-j"]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert_eq!(read(&dir, "a.html.erb"), original);

    // Writing a leading `-` after `<%=` is Ruby to Erubi.
    std::fs::write(dir.path().join("a.html.erb"), "<p><%=foo(1)%></p>\n").expect("write");
    let out = rwr(&["rewrite", "foo($A)", "--replace=-foo($A)", path]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(read(&dir, "a.html.erb"), "<p><%=-foo(1)%></p>\n");

    // `x =%>` is the statement `x`, not an assignment from the next tag.
    std::fs::write(dir.path().join("a.html.erb"), "<% x =%>\n<%= 1 %>\n").expect("write");
    let out = rwr(&["find", "$A = $B", path, "-j"]);
    let doc = json(&out);
    assert_eq!(doc["matches"], serde_json::json!([]), "{doc}");
}

/// An inline rule's messages name the flag the user typed, not a rule file's
/// keys -- in Ruby and in Python.
#[test]
fn an_inline_template_error_names_the_flag() {
    let ruby = files(&[("a.rb", "f(1)\n")]);
    let out = rwr(&[
        "check",
        "f($X)",
        "-r",
        "g($Y)",
        ruby.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("`-r` uses $Y"), "{err}");
    assert!(
        !err.contains("`rewrite:`") && !err.contains("`match:`"),
        "{err}"
    );

    let python = files(&[("a.py", "f(1)\n")]);
    let out = rwr(&[
        "check",
        "f($X)",
        "-r",
        "g(_)",
        python.path().to_str().unwrap(),
    ]);
    let err = stderr(&out);
    assert!(err.contains("`-r`"), "{err}");
    assert!(
        !err.contains("`rewrite:`") && !err.contains("`match:`"),
        "{err}"
    );
}

/// An opt-in family is reported, not run, by `all`, and runs when named: a
/// family `all` left out must not read as one that found nothing.
#[test]
fn check_all_names_the_opt_in_slop_family_and_check_slop_runs_it() {
    let dir = files(&[(
        "widget.rb",
        "def load\n  file.unlnk\nrescue => e\n  nil\nend\n",
    )]);
    let path = arg(&dir, "widget.rb");

    let out = rwr(&["check", "all", &path, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(json(&out)["findings"], serde_json::json!([]));
    assert!(
        stderr(&out).contains("`slop` is opt-in"),
        "{}",
        stderr(&out)
    );
    // The machine-readable document says so too, or a skipped family reads
    // as a clean one.
    assert_eq!(
        json(&out)["opt_in_skipped"],
        serde_json::json!(["slop", "webmock"])
    );

    // slop is review as well as opt-in: its findings do not fail `check`.
    let out = rwr(&["check", "slop", &path, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let finding = &json(&out)["findings"][0];
    assert_eq!(finding["rule"], "slop/swallowed-rescue");
    assert!(finding["review"].is_string(), "{finding}");
    assert!(!stderr(&out).contains("opt-in"), "{}", stderr(&out));
    assert!(json(&out).get("opt_in_skipped").is_none(), "{}", json(&out));
}

/// `webmock` rewrites specs other people own, so `all` must not reach it.
#[test]
fn check_all_leaves_out_the_webmock_family_and_check_webmock_runs_it() {
    let dir = files(&[(
        "widget_spec.rb",
        "stub_request(:get, url).to_return(status: 200, body: \"ok\")\n",
    )]);
    let path = arg(&dir, "widget_spec.rb");

    let out = rwr(&["check", "all", &path, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(json(&out)["changed"], serde_json::json!([]));
    assert!(
        stderr(&out).contains("`webmock` is opt-in"),
        "{}",
        stderr(&out)
    );

    let out = rwr(&["check", "webmock", &path, "-j"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert_eq!(
        json(&out)["changed"][0]["rules"][0]["rule"],
        "webmock/default-keys"
    );
}

// ------------------------------------------------------------- review rules

/// A `review:` finding is worth a look, not a violation: it prints its reason,
/// carries it in `-j` as `review`, and leaves `check` at 0 -- while a plain
/// finding in the same run still gates, and carries no `review` at all.
#[test]
fn a_review_finding_says_why_and_does_not_fail_check() {
    let dir = files(&[
        (
            "rules/maybe.yml",
            "description: a call worth a second look\n\
             review: real when the widget is shared across threads\n\
             match: frob($X)\n",
        ),
        (
            "rules/wrong.yml",
            "description: never call zap\nmatch: zap($X)\n",
        ),
        ("only.rb", "frob(1)\n"),
        ("both.rb", "frob(1)\nzap(2)\n"),
    ]);
    let rules = arg(&dir, "rules");

    let out = rwr(&["check", &rules, &arg(&dir, "only.rb")]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.contains("not necessarily wrong"), "{text}");
    assert!(
        text.contains("real when the widget is shared across threads"),
        "{text}"
    );

    let out = rwr(&["check", &rules, &arg(&dir, "both.rb"), "-j"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    let findings = doc["findings"].as_array().expect("findings");
    assert_eq!(findings.len(), 2, "{doc}");
    assert_eq!(
        findings[0]["review"],
        "real when the widget is shared across threads"
    );
    assert!(findings[1].get("review").is_none(), "{doc}");
}

// ------------------------------------------------------------- last_link

/// `scope: { last_link: true }` rewrites only the call nothing is called on,
/// and `-e` says why the other was declined.
#[test]
fn last_link_rewrites_only_the_end_of_a_chain() {
    let dir = files(&[
        (
            "drop.yml",
            "match: $S.to_return\nscope: { last_link: true }\nrewrite: $S\n",
        ),
        ("a_spec.rb", "s.to_return\nt.to_return.times(2)\n"),
    ]);
    let out = rwr(&["rewrite", &arg(&dir, "drop.yml"), &arg(&dir, "a_spec.rb")]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(read(&dir, "a_spec.rb"), "s\nt.to_return.times(2)\n");

    let out = rwr(&[
        "check",
        &arg(&dir, "drop.yml"),
        &arg(&dir, "a_spec.rb"),
        "-e",
    ]);
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), stderr(&out));
    assert!(text.contains("last_link"), "{text}");
}

/// The same key in a Python rule, where `.` and `[` are the links too.
#[test]
fn a_python_rule_takes_last_link() {
    let dir = files(&[
        (
            "drop.yml",
            "lang: python\nmatch: $S.done()\nscope: { last_link: true }\nrewrite: $S.finish()\n",
        ),
        ("a.py", "s.done()\nt.done().then()\n"),
    ]);
    let out = rwr(&["rewrite", &arg(&dir, "drop.yml"), &arg(&dir, "a.py")]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(read(&dir, "a.py"), "s.finish()\nt.done().then()\n");
}

/// `review:` is language-neutral: a Python rule takes it as a Ruby one does.
#[test]
fn a_python_rule_takes_review() {
    let dir = files(&[
        (
            "maybe.yml",
            "lang: python\nreview: real when x is user input\nmatch: frob($X)\n",
        ),
        ("t.py", "frob(1)\n"),
    ]);
    let out = rwr(&["check", &arg(&dir, "maybe.yml"), &arg(&dir, "t.py"), "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        json(&out)["findings"][0]["review"],
        "real when x is user input"
    );
}

/// A review finding is a question and a rewrite is an answer: a rule claiming
/// both is refused at load, before any file is touched.
#[test]
fn a_review_rule_with_a_rewrite_is_refused_at_load() {
    let dir = files(&[
        (
            "both.yml",
            "review: real when it matters\nmatch: frob($X)\nrewrite: frab($X)\n",
        ),
        ("a.rb", "frob(1)\n"),
    ]);
    let out = rwr(&["rewrite", &arg(&dir, "both.yml"), &arg(&dir, "a.rb")]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(
        err.contains("review") && !err.contains("unknown field"),
        "{err}"
    );
    assert_eq!(read(&dir, "a.rb"), "frob(1)\n");
}

/// A fixture counts review findings with `finds:`, as it counts any finding.
#[test]
fn rwr_test_counts_review_findings() {
    let dir = files(&[(
        "maybe.yml",
        "review: real when it matters\nmatch: frob($X)\n\
         tests:\n  - input: \"frob(1)\\n\"\n    finds: 1\n",
    )]);
    let out = rwr(&["test", &arg(&dir, "maybe.yml")]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
}

// --------------------------------------- Ruby templates, guard and coordinates

/// A template ending in a comment would comment out the code after every
/// site on its line. Refused at load, rule file or inline, and nothing is
/// written.
#[test]
fn a_ruby_template_ending_in_a_comment_is_refused() {
    let src = "resp = old_fetch(url).json\n\
               old_fetch(url).each { |x| x }\n\
               old_fetch(url) && go\n";
    let dir = files(&[
        ("a.rb", src),
        (
            "mig.yml",
            "id: mig/fetch\nmatch: old_fetch($U)\nrewrite: \"http.get($U)  # TODO: check\"\n",
        ),
    ]);
    let out = rwr(&["rewrite", &arg(&dir, "mig.yml"), &arg(&dir, "a.rb")]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("comment"), "{}", stderr(&out));
    assert_eq!(read(&dir, "a.rb"), src);

    let out = rwr(&[
        "rewrite",
        "old_fetch($U)",
        "-r",
        "http_get($U)  # TODO: check",
        &arg(&dir, "a.rb"),
    ]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert_eq!(read(&dir, "a.rb"), src);
}

/// A comment with more template after it is written, not dropped.
#[test]
fn a_ruby_template_comment_inside_it_is_written() {
    let dir = files(&[("a.rb", "resp = old_fetch(url).json\n")]);
    let out = rwr(&[
        "rewrite",
        "old_fetch($U)",
        "-r",
        "http_get(\n  $U, # TODO: check\n)",
        &arg(&dir, "a.rb"),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        read(&dir, "a.rb"),
        "resp = http_get(\n  url, # TODO: check\n).json\n"
    );
}

/// A deleting rule ahead of the one under test, so every later offset
/// moves by the three lines it removes.
const DELETE_DEBUG: &str = "id: a1\nmatch: debug($X)\nrewrite: \"\"\n";

/// A later rule scopes by the file's own lines, not by the text an earlier
/// rule rewrote: `puts(3)` sits on a changed line of the file.
#[test]
fn a_later_ruby_rule_scopes_by_the_files_lines() {
    let dir = files(&[
        ("rules/a.yml", DELETE_DEBUG),
        (
            "rules/c.yml",
            "id: c3\nmatch: puts($X)\nrewrite: warn($X)\n",
        ),
        (
            "src/t.rb",
            "def f\n  debug(\n    1\n  )\n  x = 1\n  y = 2\n  puts(2)\nend\n",
        ),
    ]);
    let path = dir.path();
    git(path, &["init", "-q", "--initial-branch=main", "."]);
    git(path, &["config", "user.email", "t@e.st"]);
    git(path, &["config", "user.name", "t"]);
    git(path, &["add", "-A"]);
    git(path, &["commit", "-qm", "base"]);
    std::fs::write(
        path.join("src/t.rb"),
        "def f\n  debug(\n    2\n  )\n  x = 1\n  y = 2\n  puts(3)\nend\n",
    )
    .expect("write");

    let out = rwr(&["rewrite", &arg(&dir, "rules"), &arg(&dir, "src"), "--diff"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        read(&dir, "src/t.rb"),
        "def f\n  x = 1\n  y = 2\n  warn(3)\nend\n"
    );
}

/// Findings, refusals and suppressions after an earlier rule's rewrite name
/// the file's own lines; a directive the rewrite deleted is still audited.
#[test]
fn a_later_ruby_rule_reports_the_files_lines() {
    let src = "def f\n  debug(\n    1\n  )\n  x = 1\n  y = 2\n  puts(2)\nend\n";
    let dir = files(&[
        ("rules/a.yml", DELETE_DEBUG),
        ("rules/c.yml", "id: c3\nmatch: puts($X)\n"),
        ("src/t.rb", src),
    ]);
    let check = |dir: &tempfile::TempDir| {
        json(&rwr(&["check", &arg(dir, "rules"), &arg(dir, "src"), "-j"]))
    };
    let doc = check(&dir);
    let finding = &doc["findings"][0];
    assert_eq!(finding["line"], 7, "{doc}");
    assert_eq!(finding["byte_start"], src.find("puts").unwrap(), "{doc}");

    std::fs::write(
        dir.path().join("rules/c.yml"),
        "id: c3\nmatch: compute_name($X)\nrewrite: full_name\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("src/t.rb"),
        "def f\n  debug(\n    1\n  )\n  full_name = 1\n  y = 2\n  compute_name(1)\nend\n",
    )
    .expect("write");
    let doc = check(&dir);
    assert_eq!(doc["refused"][0]["line"], 7, "{doc}");
    assert!(
        doc["refused"][0]["reason"]
            .as_str()
            .is_some_and(|r| r.starts_with("line 7")),
        "{doc}"
    );

    std::fs::write(
        dir.path().join("rules/c.yml"),
        "id: c3\nmatch: puts($X)\nrewrite: warn($X)\n",
    )
    .expect("write");
    std::fs::write(
        dir.path().join("src/t.rb"),
        "# rwr:ignore c3 -- nothing here\ndebug(1)\nputs(2) # rwr:ignore c3 -- kept\n",
    )
    .expect("write");
    let doc = check(&dir);
    assert_eq!(doc["suppressed"][0]["line"], 3, "{doc}");
    assert_eq!(doc["stale_suppressions"][0]["line"], 1, "{doc}");
}

// ------------------------------------------------------ splat captures (D141)

/// A plain `$A` binds a splat, so a rename reaches `f(*xs)`; written back
/// as a call argument it still spreads. Written where only a value goes, the
/// file is refused, named in `refused` with its line, and left as it was.
#[test]
fn a_python_splat_capture_lands_only_where_it_spreads() {
    let src = "f(a)\nf(*xs)\n";
    let dir = files(&[("t.py", src)]);
    let out = rwr(&["find", "f($A)", &arg(&dir, "t.py"), "-j"]);
    assert_eq!(json(&out)["matches"].as_array().map(Vec::len), Some(2));

    let out = rwr(&["rewrite", "f($A)", "-r", "g(h9($A))", &arg(&dir, "t.py")]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(read(&dir, "t.py"), "g(h9(a))\ng(h9(*xs))\n");

    std::fs::write(dir.path().join("t.py"), src).expect("write");
    let out = rwr(&[
        "rewrite",
        "f($A)",
        "-r",
        "f($A + 1)",
        &arg(&dir, "t.py"),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["refused"][0]["line"], 2, "{doc}");
    assert!(
        doc["refused"][0]["reason"]
            .as_str()
            .is_some_and(|r| r.contains("$A") && r.contains("splat")),
        "{doc}"
    );
    assert_eq!(read(&dir, "t.py"), src);
}

/// Ruby's `$A` binds `*xs`, `**h` and a bare `k: 1`. The positional splat
/// may land as an argument or array element; keyword arguments only as a
/// call's last argument. Anywhere else the file is refused with its line.
#[test]
fn a_ruby_splat_capture_lands_only_where_it_spreads() {
    // (source line, template, what is written, or `None` when refused)
    let cases = [
        ("f(*xs)", "g(h9($A))", Some("g(h9(*xs))")),
        ("f(*xs)", "[$A, 1]", Some("[*xs, 1]")),
        ("f(*xs)", "f($A + 1)", None),
        ("f(*xs)", "{k: $A}", None),
        ("f(**h)", "g(1, $A)", Some("g(1, **h)")),
        ("f(k: 1)", "g(h9($A))", Some("g(h9(k: 1))")),
        ("f(k: 1)", "g($A, 2)", None),
        ("f(k: 1)", "[$A]", None),
        ("f(**h)", "x = $A", None),
    ];
    for (line, template, want) in cases {
        let src = format!("y = 1\n{line}\n");
        let dir = files(&[("t.rb", &src)]);
        let out = rwr(&["rewrite", "f($A)", "-r", template, &arg(&dir, "t.rb"), "-j"]);
        match want {
            Some(written) => {
                assert_eq!(out.status.code(), Some(0), "{template}: {}", stderr(&out));
                assert_eq!(
                    read(&dir, "t.rb"),
                    format!("y = 1\n{written}\n"),
                    "{template}"
                );
            }
            None => {
                assert_eq!(out.status.code(), Some(5), "{template}: {}", stderr(&out));
                let doc = json(&out);
                assert_eq!(doc["refused"][0]["line"], 2, "{template}: {doc}");
                assert!(
                    doc["refused"][0]["reason"]
                        .as_str()
                        .is_some_and(|r| r.contains("$A")),
                    "{template}: {doc}"
                );
                assert_eq!(read(&dir, "t.rb"), src, "{template}");
            }
        }
    }
}

/// In an ERB template the refusal names the template's own line.
#[test]
fn an_erb_splat_refusal_names_the_templates_line() {
    let src = "<p>hi</p>\n<%= f(*xs) %>\n";
    let dir = files(&[("show.html.erb", src)]);
    let out = rwr(&[
        "rewrite",
        "f($A)",
        "-r",
        "f($A + 1)",
        &arg(&dir, "show.html.erb"),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["refused"][0]["line"], 2, "{doc}");
    assert!(
        doc["refused"][0]["reason"]
            .as_str()
            .is_some_and(|r| r.contains("$A captured the splat")),
        "{doc}"
    );
    assert_eq!(read(&dir, "show.html.erb"), src);
}

/// A splat site inside a wider edit writes nothing this pass: the outer site
/// is written and the inner one deferred (exit 4), in both languages, rather
/// than the whole file refused.
#[test]
fn a_nested_splat_site_is_deferred_not_refused() {
    for (name, src, want) in [
        ("t.rb", "f(f(k: 1))\n", "f(f(k: 1) + 1)\n"),
        ("t.py", "f(f(*xs))\n", "f(f(*xs) + 1)\n"),
    ] {
        let dir = files(&[(name, src)]);
        let out = rwr(&["rewrite", "f($A)", "-r", "f($A + 1)", &arg(&dir, name)]);
        assert_eq!(out.status.code(), Some(4), "{name}: {}", stderr(&out));
        assert_eq!(read(&dir, name), want, "{name}");
    }
}

// ---------------------------------------------- templates, first-class

/// The template every test in this block reads: a finding site on line 3,
/// below HTML, so a stitched-program coordinate cannot pass for a template one.
const PAGE: &str = "<h1>Widgets</h1>\n<p>\n  <%= foo(1) %>\n</p>\n";

/// A finding rule reports in a template as in a `.rb` file, at the template's
/// own line, column and bytes.
#[test]
fn a_finding_rule_reports_in_a_template() {
    let dir = files(&[
        ("a.rb", "foo(1)\n"),
        ("page.html.erb", PAGE),
        ("r.yml", "id: no-foo\nmatch: foo($A)\ndescription: no foo\n"),
    ]);
    let out = rwr(&[
        "check",
        &arg(&dir, "r.yml"),
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    let findings = doc["findings"].as_array().expect("findings");
    assert_eq!(findings.len(), 2, "{doc}");
    let page = findings
        .iter()
        .find(|f| f["file"].as_str().unwrap().ends_with("page.html.erb"))
        .expect("the template's finding");
    let at = PAGE.find("foo").unwrap();
    assert_eq!(page["line"], 3, "{doc}");
    assert_eq!(page["col"], 7, "{doc}");
    assert_eq!(page["byte_start"], at, "{doc}");
    assert_eq!(page["byte_end"], at + "foo(1)".len(), "{doc}");
    assert_eq!(page["text"], "foo(1)", "{doc}");
    assert_eq!(page["rule"], "no-foo", "{doc}");
    assert_eq!(doc["templates_skipped"], 0, "{doc}");
}

/// A `review:` rule's template finding carries its reason and gates nothing.
#[test]
fn a_review_finding_in_a_template_is_a_question() {
    let dir = files(&[
        ("page.html.erb", PAGE),
        (
            "r.yml",
            "id: maybe-foo\nmatch: foo($A)\ndescription: foo\nreview: real when foo is slow\n",
        ),
    ]);
    let out = rwr(&[
        "check",
        &arg(&dir, "r.yml"),
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(
        doc["findings"][0]["review"], "real when foo is slow",
        "{doc}"
    );
}

// ---------------------------------------------- template directives

const NO_FOO: &str = "id: no-foo\nmatch: foo($A)\ndescription: no foo\n";

/// `check` with `NO_FOO` over every template in a temp repo.
fn check_templates(dir: &tempfile::TempDir, json: bool) -> Output {
    let rule = arg(dir, "r.yml");
    let mut args = vec!["check", rule.as_str(), dir.path().to_str().unwrap()];
    if json {
        args.push("-j");
    }
    rwr(&args)
}

/// An ERB directive covers the finding beside it in the template: on its own
/// line when it shares one, on the next line when it stands alone -- as a
/// comment tag or as a Ruby comment in a multi-line tag.
#[test]
fn a_template_directive_accepts_the_finding_beside_it() {
    let dir = files(&[
        (
            "leading.html.erb",
            "<p>\n<%# rwr:ignore no-foo %>\n<%= foo(1) %>\n</p>\n",
        ),
        (
            "trailing.html.erb",
            "<p><%= foo(1) %></p> <%# rwr:ignore no-foo -- trusted %>\n",
        ),
        (
            "block.html.erb",
            "<%\n  # rwr:ignore no-foo\n  # a note about why\n  x = foo(1)\n%>\n",
        ),
        ("r.yml", NO_FOO),
    ]);
    let out = check_templates(&dir, true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["findings"], serde_json::json!([]), "{doc}");
    assert_eq!(doc["suppressed"].as_array().map(Vec::len), Some(3), "{doc}");
    assert_eq!(doc["stale_suppressions"], serde_json::json!([]), "{doc}");
    assert!(
        doc["template_directives"].is_null(),
        "none unhonoured: {doc}"
    );
}

/// `<%-#` is a comment tag, as in Erubi: its prose is not read as Ruby, and a
/// directive in it is a directive.
#[test]
fn a_trimming_comment_tag_is_a_comment() {
    let dir = files(&[
        ("prose.html.erb", "<%-# see foo(1) %>\n<p>hi</p>\n"),
        ("odd.html.erb", "<%-# don't (show) this %>\n<p>hi</p>\n"),
        (
            "directive.html.erb",
            "<%-# rwr:ignore no-foo %>\n<%= foo(1) %>\n",
        ),
        ("r.yml", NO_FOO),
    ]);
    let out = check_templates(&dir, true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["findings"], serde_json::json!([]), "{doc}");
    assert_eq!(doc["suppressed"].as_array().map(Vec::len), Some(1), "{doc}");
    assert!(
        !stderr(&out).contains("could not be parsed"),
        "{}",
        stderr(&out)
    );
}

/// One line too far is not covered: a directive alone on its line reaches only
/// the next line, a blank line stops it, and one sharing a line keeps to it.
#[test]
fn a_template_directive_does_not_reach_past_its_line() {
    let dir = files(&[
        (
            "html.html.erb",
            "<%# rwr:ignore no-foo %>\n<p>\n<%= foo(1) %>\n",
        ),
        (
            "blank.html.erb",
            "<%# rwr:ignore no-foo %>\n\n<%= foo(1) %>\n",
        ),
        (
            "trailing.html.erb",
            "<p></p> <%# rwr:ignore no-foo %>\n<%= foo(1) %>\n",
        ),
        ("r.yml", NO_FOO),
    ]);
    let out = check_templates(&dir, true);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["findings"].as_array().map(Vec::len), Some(3), "{doc}");
    assert_eq!(doc["suppressed"], serde_json::json!([]), "{doc}");
    // Each directive accepted nothing, so each is stale rather than silent.
    assert_eq!(
        doc["stale_suppressions"].as_array().map(Vec::len),
        Some(3),
        "{doc}"
    );
}

/// A directive whose finding is gone is reported stale, at the directive's own
/// template line.
#[test]
fn a_stale_template_directive_is_reported() {
    let dir = files(&[
        (
            "page.html.erb",
            "<h1>Widgets</h1>\n<%# rwr:ignore no-foo %>\n<%= bar(1) %>\n",
        ),
        ("r.yml", NO_FOO),
    ]);
    let out = check_templates(&dir, true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    let stale = doc["stale_suppressions"].as_array().expect("stale");
    assert_eq!(stale.len(), 1, "{doc}");
    assert!(
        stale[0]["file"]
            .as_str()
            .unwrap()
            .ends_with("page.html.erb")
    );
    assert_eq!(stale[0]["line"], 2, "{doc}");
    assert_eq!(stale[0]["rule"], "no-foo", "{doc}");
}

/// `-e` says why a template's candidate was declined, as it does for a `.rb`
/// file, at the template's own line.
#[test]
fn explain_reports_a_template_rejection() {
    let dir = files(&[
        ("a.rb", "foo(2)\n"),
        ("b.html.erb", "<p>hi</p>\n<%= foo(2) %>\n"),
        (
            "r.yml",
            "id: one-foo\nmatch: foo($A)\nwhere:\n  $A: { value: [1] }\ndescription: x\n",
        ),
    ]);
    let rule = arg(&dir, "r.yml");
    let out = rwr(&["check", &rule, dir.path().to_str().unwrap(), "-e", "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    let rejections = doc["rejections"].as_array().expect("rejections");
    assert_eq!(rejections.len(), 2, "{doc}");
    let template = rejections
        .iter()
        .find(|r| r["file"].as_str().unwrap().ends_with("b.html.erb"))
        .expect("the template's rejection");
    assert_eq!(template["line"], 2, "{doc}");
    assert_eq!(template["constraint"], "value", "{doc}");
}

/// A line scope narrows `-e` in a template and in Python, as in a `.rb` file.
#[test]
fn explain_keeps_to_the_scoped_line_in_templates_and_python() {
    let value = "match: foo($A)\nwhere:\n  $A: { value: [1] }\ndescription: x\n";
    let dir = files(&[
        ("b.html.erb", "<%= foo(2) %>\n<%= foo(3) %>\n"),
        ("c.py", "foo(2)\nfoo(3)\n"),
        ("r.yml", value),
    ]);
    std::fs::write(dir.path().join("p.yml"), format!("lang: python\n{value}")).expect("write");
    for (rule, file) in [("r.yml", "b.html.erb:2"), ("p.yml", "c.py:2")] {
        let out = rwr(&["check", &arg(&dir, rule), &arg(&dir, file), "-e", "-j"]);
        let doc = json(&out);
        let lines: Vec<_> = doc["rejections"]
            .as_array()
            .expect("rejections")
            .iter()
            .map(|r| r["line"].clone())
            .collect();
        assert_eq!(lines, [serde_json::json!(2)], "{file}: {doc}");
    }
}

/// A stale directive in a `.rb` file is reported even when nothing in the file
/// could match the rule, as it is in a template.
#[test]
fn a_stale_directive_is_reported_where_no_rule_could_match() {
    let dir = files(&[
        ("gone.rb", "# rwr:ignore legacy-call\nbar(1)\n"),
        ("plain.rb", "bar(2)\n"),
        (
            "r.yml",
            "id: legacy-call\nmatch: foo($A)\ndescription: no foo\n",
        ),
    ]);
    let out = check_templates(&dir, true);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    let stale = doc["stale_suppressions"].as_array().expect("stale");
    assert_eq!(stale.len(), 1, "{doc}");
    assert!(stale[0]["file"].as_str().unwrap().ends_with("gone.rb"));
    assert_eq!(stale[0]["rule"], "legacy-call", "{doc}");
}

/// A directive naming a rule the run lacks is reported unknown, and the
/// finding it meant to accept is still reported. A bare one is malformed.
#[test]
fn an_unknown_or_bare_template_directive_is_reported() {
    let dir = files(&[
        (
            "typo.html.erb",
            "<%# rwr:ignore style/no-foo %>\n<%= foo(1) %>\n",
        ),
        ("bare.html.erb", "<%# rwr:ignore %>\n<%= foo(2) %>\n"),
        ("r.yml", NO_FOO),
    ]);
    let out = check_templates(&dir, true);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["findings"].as_array().map(Vec::len), Some(2), "{doc}");
    let unknown = doc["unknown_suppressions"].as_array().expect("unknown");
    assert_eq!(unknown.len(), 1, "{doc}");
    assert_eq!(unknown[0]["rule"], "style/no-foo", "{doc}");
    assert_eq!(unknown[0]["did_you_mean"], "no-foo", "{doc}");
    let malformed = doc["malformed_directives"].as_array().expect("malformed");
    assert_eq!(malformed.len(), 1, "{doc}");
    assert!(
        malformed[0]["file"]
            .as_str()
            .unwrap()
            .ends_with("bare.html.erb")
    );
    assert!(
        doc["template_directives"].is_null(),
        "none unhonoured: {doc}"
    );
}

/// `rewrite` leaves an accepted template site alone and writes the rest.
#[test]
fn rewrite_skips_an_accepted_template_site() {
    let dir = files(&[
        (
            "page.html.erb",
            "<%# rwr:ignore t/foo %>\n<%= foo(1) %>\n<%= foo(2) %>\n",
        ),
        ("r.yml", "id: t/foo\nmatch: foo($A)\nrewrite: bar($A)\n"),
    ]);
    let out = rwr(&["rewrite", &arg(&dir, "r.yml"), dir.path().to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        read(&dir, "page.html.erb"),
        "<%# rwr:ignore t/foo %>\n<%= foo(1) %>\n<%= bar(2) %>\n"
    );
}

/// Text and `-j` give the same account of a template's directives.
#[test]
fn template_directives_read_the_same_in_both_planes() {
    let dir = files(&[
        (
            "page.html.erb",
            "<%= foo(1) %> <%# rwr:ignore no-foo %>\n<%# rwr:ignore no-foo %>\n<p></p>\n\
             <%# rwr:ignore style/no-foo %>\n<%= foo(2) %>\n",
        ),
        ("r.yml", NO_FOO),
    ]);
    let doc = json(&check_templates(&dir, true));
    let err = stderr(&check_templates(&dir, false));
    let count = |key: &str| doc[key].as_array().map_or(0, Vec::len);
    assert_eq!(count("findings"), 1, "{doc}");
    assert_eq!(count("suppressed"), 1, "{doc}");
    assert_eq!(count("stale_suppressions"), 1, "{doc}");
    assert_eq!(count("unknown_suppressions"), 1, "{doc}");
    assert!(err.contains("1 finding(s) accepted"), "{err}");
    assert!(err.contains("1 stale rwr:ignore"), "{err}");
    assert!(err.contains("page.html.erb:2: no-foo"), "{err}");
    assert!(err.contains("1 rwr:ignore rule id(s) name a rule"), "{err}");
    assert!(err.contains("page.html.erb:4: style/no-foo"), "{err}");
}

/// Outside an ERB comment -- in Haml, or in an HTML comment -- a directive is
/// reported as honouring nothing, and its finding stands.
#[test]
fn a_directive_outside_an_erb_comment_is_reported_not_honoured() {
    let dir = files(&[
        (
            "page.html.erb",
            "<!-- rwr:ignore no-foo -->\n<%= foo(1) %>\n",
        ),
        ("page.html.haml", "-# rwr:ignore no-foo\n= foo(1)\n"),
        ("r.yml", NO_FOO),
    ]);
    let out = check_templates(&dir, true);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["findings"].as_array().map(Vec::len), Some(1), "{doc}");
    assert_eq!(doc["suppressed"], serde_json::json!([]), "{doc}");
    assert_eq!(
        doc["template_directives"].as_array().map(Vec::len),
        Some(2),
        "{doc}"
    );
}

/// A template directive accepting part of a rename refuses the run, as a `.rb`
/// one does (D110): the view would keep calling a method that no longer exists.
#[test]
fn a_template_directive_accepting_part_of_a_rename_refuses() {
    let account = "class Account\n  def display_name\n    @n\n  end\nend\n";
    let page = "<%# rwr:ignore Account#display_name %>\n<%= Account.new.display_name %>\n";
    let dir = files(&[("account.rb", account), ("show.html.erb", page)]);
    let out = rwr(&[
        "rewrite",
        "Account#display_name",
        "-r",
        "full_name",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("accept part of a rename"),
        "{}",
        stderr(&out)
    );
    assert_eq!(read(&dir, "account.rb"), account);
    assert_eq!(read(&dir, "show.html.erb"), page);
}

/// A template refused in a run that renames refuses the whole run (D110,
/// D120): writing the definition while the refused view keeps the old call
/// is a half-applied rename.
#[test]
fn a_refused_template_refuses_the_rename_it_holds() {
    let account = "class Account\n  def display_name\n    @n\n  end\nend\n";
    let page = "<%= Account.new.display_name %>\n<%= foo(b: 1, a: 2) %>\n";
    let dir = files(&[
        ("account.rb", account),
        ("show.html.erb", page),
        (
            "rules/rename.yml",
            "method: Account#display_name\nrename: full_name\n",
        ),
        // Refuses in the template: the reorder moves arguments.
        (
            "rules/reorder.yml",
            "id: reorder\nmatch: \"foo(a: $A, b: $B)\"\nrewrite: \"foo(b: $B, a: $A)\"\n",
        ),
    ]);
    let out = rwr(&[
        "rewrite",
        &arg(&dir, "rules"),
        &arg(&dir, "account.rb"),
        &arg(&dir, "show.html.erb"),
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("cannot take this rename"),
        "{}",
        stderr(&out)
    );
    assert_eq!(read(&dir, "account.rb"), account);
    assert_eq!(read(&dir, "show.html.erb"), page);
}

/// `--diff` scopes a template's findings by line, as it scopes its rewrites.
#[test]
fn a_diff_scopes_template_findings_by_line() {
    let dir = committed(&[
        ("untouched.html.erb", "<p><%= foo(1) %></p>\n"),
        ("touched.html.erb", "<p><%= foo(1) %></p>\n<p>hi</p>\n"),
        ("r.yml", "id: no-foo\nmatch: foo($A)\ndescription: no foo\n"),
    ]);
    std::fs::write(
        dir.path().join("touched.html.erb"),
        "<p><%= foo(1) %></p>\n<p>hi</p>\n<p><%= foo(2) %></p>\n",
    )
    .expect("write");
    let out = rwr(&[
        "check",
        &arg(&dir, "r.yml"),
        "--diff",
        "-j",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let doc = json(&out);
    let findings = doc["findings"].as_array().expect("findings");
    assert_eq!(findings.len(), 1, "only the added site: {doc}");
    assert!(
        findings[0]["file"]
            .as_str()
            .unwrap()
            .ends_with("touched.html.erb")
    );
    assert_eq!(findings[0]["line"], 3, "{doc}");
}

/// A designator's template site is a match, not residue: `find` and `check`
/// share the pipeline, and a site found is accounted for.
#[test]
fn a_designators_template_site_is_a_match() {
    let dir = files(&[
        (
            "account.rb",
            "class Account\n  def display_name\n    @n\n  end\nend\n",
        ),
        (
            "show.html.erb",
            "<p>\n<%= Account.new.display_name %>\n</p>\n",
        ),
    ]);
    let out = rwr(&[
        "find",
        "Account#display_name",
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    let in_view = doc["matches"]
        .as_array()
        .expect("matches")
        .iter()
        .find(|m| m["file"].as_str().unwrap().ends_with("show.html.erb"))
        .unwrap_or_else(|| panic!("the view's call is a match: {doc}"));
    assert_eq!(in_view["line"], 2, "{doc}");
    assert_eq!(doc["residue"], serde_json::json!([]), "{doc}");
}

/// A template that holds no Ruby was read whole; one with an unclosed tag was
/// not, and a finding rule says so as a rename does.
#[test]
fn a_finding_rule_names_the_templates_it_could_not_parse() {
    let dir = files(&[
        ("static.html.erb", "<p>just html</p>\n"),
        ("unclosed.html.erb", "<%= foo(1) %>\n<%= foo(2)\n"),
        ("r.yml", "id: no-foo\nmatch: foo($A)\ndescription: no foo\n"),
    ]);
    let out = rwr(&[
        "check",
        &arg(&dir, "r.yml"),
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    let doc = json(&out);
    assert_eq!(doc["templates_skipped"], 1, "{doc}");
    assert_eq!(doc["findings"], serde_json::json!([]), "{doc}");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let out = rwr(&["check", &arg(&dir, "r.yml"), dir.path().to_str().unwrap()]);
    assert!(stderr(&out).contains("not searched"), "{}", stderr(&out));
}

/// A bare `find` pattern searches a template that parses structurally, and
/// keeps the text search for one that does not.
#[test]
fn find_searches_a_parsed_template_structurally() {
    let dir = files(&[
        ("page.html.erb", PAGE),
        ("broken.html.erb", "<% if foo(2) %>\n<p>no end</p>\n"),
    ]);
    let out = rwr(&["find", "foo($A)", dir.path().to_str().unwrap(), "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    let matches = doc["matches"].as_array().expect("matches");
    assert_eq!(matches.len(), 1, "{doc}");
    assert!(
        matches[0]["file"]
            .as_str()
            .unwrap()
            .ends_with("page.html.erb")
    );
    assert_eq!(matches[0]["line"], 3, "{doc}");
    assert_eq!(matches[0]["byte_start"], PAGE.find("foo").unwrap(), "{doc}");
    assert_eq!(doc["templates_skipped"], 1, "only the broken one: {doc}");
    let text = doc["template_residue"].as_array().expect("present");
    assert_eq!(text.len(), 1, "{doc}");
    assert!(
        text[0]["file"]
            .as_str()
            .unwrap()
            .ends_with("broken.html.erb")
    );
}

/// A template rewrite is verified as a `.rb` rewrite is: valid Ruby that
/// changed what the code beside the site means is refused, at the template's
/// line, and the template keeps its bytes.
#[test]
fn a_template_rewrite_that_disturbs_its_neighbour_is_refused() {
    let page = "<p>hi</p>\n<%= foo(1) * 2 %>\n";
    let dir = files(&[
        ("page.html.erb", page),
        ("r.yml", "id: plus\nmatch: foo($A)\nrewrite: $A + 3\n"),
    ]);
    let out = rwr(&[
        "rewrite",
        &arg(&dir, "r.yml"),
        dir.path().to_str().unwrap(),
        "-j",
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let doc = json(&out);
    let refused = &doc["refused"][0];
    assert!(
        refused["file"].as_str().unwrap().ends_with("page.html.erb"),
        "{doc}"
    );
    assert_eq!(refused["line"], 2, "{doc}");
    assert_eq!(read(&dir, "page.html.erb"), page);
}

const LAYOUT: &str = "<html>\n<head><title><%= yield :title %></title></head>\n\
                      <body>\n  <%= foo(1) %>\n  <%= yield %>\n</body>\n</html>\n";

/// A layout yields at the top level, which is valid in the method body
/// ActionView compiles a template into, so it is read rather than skipped.
#[test]
fn find_reads_a_layout_that_yields() {
    let dir = files(&[("layout.html.erb", LAYOUT)]);
    let out = rwr(&["find", "foo($A)", dir.path().to_str().unwrap(), "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["templates_skipped"], 0, "{doc}");
    assert_eq!(doc["template_residue"], serde_json::json!([]), "{doc}");
    let matches = doc["matches"].as_array().expect("matches");
    assert_eq!(matches.len(), 1, "{doc}");
    assert_eq!(matches[0]["line"], 4, "{doc}");
    assert_eq!(
        matches[0]["byte_start"],
        LAYOUT.find("foo").unwrap(),
        "{doc}"
    );
}

/// A rewrite in a yielding layout lands on the template's bytes, and an
/// identity rewrite gives the template back unchanged.
#[test]
fn a_layout_that_yields_is_rewritten_in_place() {
    let dir = files(&[
        ("layout.html.erb", LAYOUT),
        ("same.yml", "id: same\nmatch: foo($A)\nrewrite: foo($A)\n"),
        ("bar.yml", "id: bar\nmatch: foo($A)\nrewrite: bar($A)\n"),
    ]);
    let root = dir.path().to_str().unwrap();

    let out = rwr(&["rewrite", &arg(&dir, "same.yml"), root, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(json(&out)["templates_skipped"], 0);
    assert_eq!(read(&dir, "layout.html.erb"), LAYOUT);

    let out = rwr(&["rewrite", &arg(&dir, "bar.yml"), root, "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        read(&dir, "layout.html.erb"),
        LAYOUT.replace("foo(1)", "bar(1)")
    );
}

/// Yielding does not excuse anything else: a template whose Ruby does not
/// parse as a method body is still skipped and counted, including a stray
/// `end` that would otherwise close the method around it.
#[test]
fn a_yielding_template_that_does_not_parse_stays_skipped() {
    let dir = files(&[
        ("open.html.erb", "<% if foo(1) %>\n<%= yield %>\n"),
        ("stray.html.erb", "<% end %>\n<%= foo(2) %>\n<%= yield %>\n"),
        ("r.yml", "id: bar\nmatch: foo($A)\nrewrite: bar($A)\n"),
    ]);
    let root = dir.path().to_str().unwrap();
    let out = rwr(&["find", "foo($A)", root, "-j"]);
    let doc = json(&out);
    assert_eq!(doc["templates_skipped"], 2, "{doc}");
    assert_eq!(doc["matches"], serde_json::json!([]), "{doc}");

    let out = rwr(&["rewrite", &arg(&dir, "r.yml"), root, "-j"]);
    assert_eq!(json(&out)["templates_skipped"], 2);
    assert_eq!(
        read(&dir, "stray.html.erb"),
        "<% end %>\n<%= foo(2) %>\n<%= yield %>\n"
    );
}

/// A pattern may hold a `yield`, as the method body it would sit in may, and
/// it matches in `.rb` methods and in a layout alike.
#[test]
fn a_pattern_can_match_a_yield() {
    let rb = "class Widget\n  def each\n    yield 1\n    yield\n  end\nend\n";
    let dir = files(&[("widget.rb", rb), ("layout.html.erb", LAYOUT)]);
    let out = rwr(&["find", "yield($A)", dir.path().to_str().unwrap(), "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    let mut starts: Vec<(String, u64)> = doc["matches"]
        .as_array()
        .expect("matches")
        .iter()
        .map(|m| {
            let file = m["file"].as_str().unwrap();
            let name = file.rsplit('/').next().unwrap().to_string();
            (name, m["byte_start"].as_u64().unwrap())
        })
        .collect();
    starts.sort();
    assert_eq!(
        starts,
        vec![
            (
                "layout.html.erb".to_string(),
                LAYOUT.find("yield :title").unwrap() as u64
            ),
            ("widget.rb".to_string(), rb.find("yield 1").unwrap() as u64),
        ],
        "{doc}"
    );

    // Tolerating `yield` excuses nothing else.
    let out = rwr(&["find", "yield(", dir.path().to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
}

/// `next`, `break` and `redo` are fragments of a block body, as `yield` is of
/// a method body. The written file is still verified, so one written outside
/// any block or loop is refused.
#[test]
fn a_pattern_and_template_can_hold_a_block_exit() {
    let src = "xs.each do |x|\n  next nil if x\n  break nil\nend\n";
    for (pattern, template, want) in [
        (
            "next nil",
            "next",
            "xs.each do |x|\n  next if x\n  break nil\nend\n",
        ),
        (
            "break nil",
            "break",
            "xs.each do |x|\n  next nil if x\n  break\nend\n",
        ),
    ] {
        let dir = files(&[("t.rb", src)]);
        let out = rwr(&["rewrite", pattern, "-r", template, &arg(&dir, "t.rb")]);
        assert_eq!(out.status.code(), Some(0), "{pattern}: {}", stderr(&out));
        assert_eq!(read(&dir, "t.rb"), want, "{pattern}");
    }

    let src = "def a\n  return nil\nend\n";
    let dir = files(&[("t.rb", src)]);
    let out = rwr(&["rewrite", "return nil", "-r", "next", &arg(&dir, "t.rb")]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert_eq!(read(&dir, "t.rb"), src);
}

/// A template may write a `yield`. The written file is still verified as Ruby,
/// so a `yield` outside any method is refused there.
#[test]
fn a_template_can_write_a_yield() {
    let dir = files(&[
        (
            "widget.rb",
            "class Widget\n  def each(&block)\n    block.call(1)\n  end\nend\n",
        ),
        ("loose.rb", "block.call(2)\n"),
    ]);
    let out = rwr(&[
        "rewrite",
        "block.call($A)",
        "-r",
        "yield($A)",
        &arg(&dir, "widget.rb"),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        read(&dir, "widget.rb"),
        "class Widget\n  def each(&block)\n    yield(1)\n  end\nend\n"
    );

    let out = rwr(&[
        "rewrite",
        "block.call($A)",
        "-r",
        "yield($A)",
        &arg(&dir, "loose.rb"),
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert_eq!(read(&dir, "loose.rb"), "block.call(2)\n");
}

/// A Python template may write `yield` or `await` only where CPython compiles
/// it; ruff parses the rest, so the context is checked on its own.
#[test]
fn a_python_template_writes_yield_and_await_only_where_they_compile() {
    let ok = "def f():\n    return foo(1)\n\nasync def g():\n    x = foo(2)\n";
    for (template, src, wrote) in [
        (
            "(yield $X)",
            ok,
            "def f():\n    return (yield 1)\n\nasync def g():\n    x = (yield 2)\n",
        ),
        (
            "await $X",
            "async def g():\n    return foo(2)\n",
            "async def g():\n    return await 2\n",
        ),
    ] {
        let dir = files(&[("a.py", src)]);
        let out = rwr(&["rewrite", "foo($X)", "-r", template, &arg(&dir, "a.py")]);
        assert_eq!(out.status.code(), Some(0), "{template}: {}", stderr(&out));
        assert_eq!(read(&dir, "a.py"), wrote, "{template}");
    }

    for (template, src) in [
        ("(yield $X)", "x = foo(1)\n"),
        ("(yield $X)", "y = [foo(i) for i in z]\n"),
        ("(yield $X)", "class K:\n    a = foo(3)\n"),
        ("(yield from $X)", "x = foo(1)\n"),
        // An async generator may not return a value.
        ("(yield $X)", "async def g():\n    return foo(2)\n"),
        ("await $X", "x = foo(1)\n"),
        ("await $X", "def f():\n    return foo(1)\n"),
    ] {
        let dir = files(&[("a.py", src)]);
        let out = rwr(&["rewrite", "foo($X)", "-r", template, &arg(&dir, "a.py")]);
        assert_eq!(out.status.code(), Some(5), "{template} in {src}");
        assert!(stderr(&out).contains("did not verify"), "{}", stderr(&out));
        assert_eq!(read(&dir, "a.py"), src, "{template}");
    }
}

/// What ruff parses and CPython's compiler refuses is refused with CPython's
/// message, whether the edit itself or code beside it becomes the error.
#[test]
fn a_python_template_is_refused_where_cpython_will_not_compile_it() {
    for (pattern, template, src, message) in [
        (
            "foo($X)",
            "from __future__ import annotations",
            "import os\nfoo(1)\n",
            "from __future__ imports must occur at the beginning of the file",
        ),
        // The edit makes an untouched future import late.
        (
            "from __future__ import annotations",
            "import os",
            "from __future__ import annotations\nfrom __future__ import division\n",
            "from __future__ imports must occur at the beginning of the file",
        ),
        (
            "import os",
            "from __future__ import nope",
            "import os\n",
            "future feature nope is not defined",
        ),
        (
            "foo($X)",
            "from os import *",
            "def f():\n    foo(1)\n",
            "import * only allowed at module level",
        ),
        (
            "foo($X)",
            "return $X",
            "def f():\n    try:\n        pass\n    except* E:\n        foo(1)\n",
            "'break', 'continue' and 'return' cannot appear in an except* block",
        ),
        (
            "foo($X)",
            "$X: int = 1",
            "def f():\n    global x\n    foo(x)\n",
            "annotated name 'x' can't be global",
        ),
        (
            "foo($X)",
            "$X: int = 1",
            "def f():\n    x = 0\n    def g():\n        nonlocal x\n        foo(x)\n",
            "annotated name 'x' can't be nonlocal",
        ),
        (
            "foo($X)",
            "$X = 1",
            "foo(__debug__)\n",
            "cannot assign to __debug__",
        ),
        (
            "foo($X)",
            "del $X",
            "foo(__debug__)\n",
            "cannot delete __debug__",
        ),
        (
            "g($X, **$K)",
            "g($X, k=1, **$K)",
            "g(1, k=2)\n",
            "keyword argument repeated: k",
        ),
        (
            "len($X) > 0",
            "(n := len($X)) > 0",
            "class K:\n    ys = [y for y in xs if len(y) > 0]\n",
            "assignment expression within a comprehension cannot be used in a class body",
        ),
        (
            "sorted($X)",
            "(s := sorted($X))",
            "out = [v for v in sorted(xs)]\n",
            "assignment expression cannot be used in a comprehension iterable expression",
        ),
        (
            "len($X) > 0",
            "(n := len($X)) > 0",
            "ok = [n for n in xs if len(n) > 0]\n",
            "assignment expression cannot rebind comprehension iteration variable 'n'",
        ),
        (
            "warn($X)",
            "log($X)",
            "def f():\n    warn(1)\n    global log\n    log = None\n",
            "name 'log' is used prior to global declaration",
        ),
        (
            "f($A)",
            "g(__debug__=$A)",
            "f(1)\n",
            "cannot assign to __debug__",
        ),
        (
            "import os",
            "lazy import os",
            "def f():\n    import os\n",
            "lazy import not allowed inside functions",
        ),
        // The edit removes the binding an untouched `nonlocal` needs.
        (
            "x = 0",
            "y = 0",
            "def g():\n    x = 0\n    def f():\n        nonlocal x\n        x += 1\n",
            "no binding for nonlocal 'x' found",
        ),
        (
            "foo($X)",
            "x = $X",
            "def g():\n    x = 0\n    def f():\n        foo(1)\n        nonlocal x\n",
            "name 'x' is assigned to before nonlocal declaration",
        ),
        (
            "foo($X)",
            "z: (w := $X) = 1",
            "def f():\n    foo(1)\n",
            "named expression cannot be used within an annotation",
        ),
        (
            "foo($X)",
            "await $X",
            "async def f():\n    def g():\n        return [foo(i) for i in y]\n",
            "asynchronous comprehension outside of an asynchronous function",
        ),
    ] {
        let dir = files(&[("a.py", src)]);
        let out = rwr(&["rewrite", pattern, "-r", template, &arg(&dir, "a.py")]);
        assert_eq!(out.status.code(), Some(5), "{template} in {src}");
        assert!(stderr(&out).contains(message), "{}", stderr(&out));
        assert_eq!(read(&dir, "a.py"), src, "{template}");
    }

    // Each compiles, so each is written.
    for (pattern, template, src) in [
        (
            "import os",
            "from __future__ import annotations",
            "\"\"\"doc\"\"\"\nimport os\n",
        ),
        ("foo($X)", "from os import *", "foo(1)\n"),
        ("foo($X)", "$X: int = 1", "global x\nfoo(x)\n"),
        (
            "foo($X)",
            "return $X",
            "def f():\n    try:\n        pass\n    except* E:\n        def g():\n            foo(1)\n",
        ),
        (
            "foo($X)",
            "break",
            "def f():\n    try:\n        pass\n    except* E:\n        for i in y:\n            foo(1)\n",
        ),
        ("g($X, k=$K)", "g($X, j=$K)", "g(1, k=2)\n"),
        // A lambda is a function scope: the walrus binds there, and the
        // global declaration is not its own.
        (
            "len($X) > 0",
            "(n := len($X)) > 0",
            "class K:\n    f = lambda: [y for y in xs if len(y) > 0]\n",
        ),
        (
            "warn($X)",
            "log($X)",
            "def f():\n    g = lambda: warn(1)\n    global log\n",
        ),
        ("import os", "lazy import os", "import os\n"),
    ] {
        let dir = files(&[("a.py", src)]);
        let out = rwr(&["rewrite", pattern, "-r", template, &arg(&dir, "a.py")]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{template} in {src}: {}",
            stderr(&out)
        );
        assert_ne!(read(&dir, "a.py"), src, "{template}");
    }
}

// ---- Rule language: `.` versus `&.`, negative scope ------------------------

/// A rename reaches every spelling of a call on a resolved receiver, `&.`
/// included, and keeps the `&.` it found: the designator writes both
/// operators, because a pattern's `.` no longer matches `&.`.
#[test]
fn a_rename_reaches_and_keeps_safe_navigation() {
    let source = [
        "class Account",
        "  def label = 1",
        "end",
        "",
        "a = Account.new",
        "a.label",
        "a&.label(1)",
        "a&.send(:label)",
        "",
    ]
    .join("\n");
    let dir = fixture(&source);
    let out = rwr(&[
        "rewrite",
        "Account#label",
        "-r",
        "caption",
        dir.path().to_str().expect("utf8"),
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = std::fs::read_to_string(dir.path().join("fixture.rb")).expect("read");
    for want in [
        "def caption",
        "a.caption\n",
        "a&.caption(1)",
        "a&.send(:caption)",
    ] {
        assert!(after.contains(want), "missing {want}: {after}");
    }
}

/// A pattern means the operator it spells: `.` finds only `.`, `&.` only `&.`.
#[test]
fn a_patterns_dot_and_safe_navigation_find_only_themselves() {
    let dir = files(&[("t.rb", "h.fetch(k, nil)\nh&.fetch(k, nil)\n")]);
    for (pattern, line) in [("$H.fetch($K, nil)", 1), ("$H&.fetch($K, nil)", 2)] {
        let out = rwr(&["find", pattern, &arg(&dir, "t.rb"), "-j"]);
        assert_eq!(out.status.code(), Some(0), "{pattern}: {}", stderr(&out));
        let doc = json(&out);
        let matches = doc["matches"].as_array().expect("matches");
        assert_eq!(matches.len(), 1, "{pattern}: {doc}");
        assert_eq!(matches[0]["line"], line, "{pattern}: {doc}");
    }

    // Operator assignments too: the call inside `+=` is a call like any other.
    let dir = files(&[(
        "t.rb",
        "a.size += 1\na&.size += 1\na.size ||= 1\na&.size ||= 1\na.size &&= 1\na&.size &&= 1\n",
    )]);
    for (pattern, line) in [
        ("$X.size += $V", 1),
        ("$X&.size += $V", 2),
        ("$X.size ||= $V", 3),
        ("$X&.size ||= $V", 4),
        ("$X.size &&= $V", 5),
        ("$X&.size &&= $V", 6),
    ] {
        let out = rwr(&["find", pattern, &arg(&dir, "t.rb"), "-j"]);
        assert_eq!(out.status.code(), Some(0), "{pattern}: {}", stderr(&out));
        let doc = json(&out);
        let matches = doc["matches"].as_array().expect("matches");
        assert_eq!(matches.len(), 1, "{pattern}: {doc}");
        assert_eq!(matches[0]["line"], line, "{pattern}: {doc}");
    }
}

/// A template's operator is what gets written (D143): adding or dropping `&.`
/// is an edit, alone or beside a rename, never a silent no-op.
#[test]
fn a_template_writes_its_own_call_operator() {
    for (pattern, template, want) in [
        ("$X&.foo", "$X.foo", "a.foo\nb.foo\n"),
        ("$X.foo", "$X&.foo", "a&.foo\nb&.foo\n"),
        ("$X&.foo", "$X.bar", "a.foo\nb.bar\n"),
        ("$X.foo", "$X&.bar", "a&.bar\nb&.foo\n"),
    ] {
        let dir = files(&[("t.rb", "a.foo\nb&.foo\n")]);
        let out = rwr(&["rewrite", pattern, "-r", template, &arg(&dir, "t.rb")]);
        assert_eq!(out.status.code(), Some(0), "{pattern}: {}", stderr(&out));
        let after = std::fs::read_to_string(dir.path().join("t.rb")).expect("read");
        assert_eq!(after, want, "{pattern} -> {template}");
    }
}

/// An operator assignment's call operator is written like a plain call's.
#[test]
fn a_template_writes_the_call_operator_of_an_operator_assignment() {
    let src = "a.size += 1\nb&.size += 1\nc.size ||= 1\nd.size &&= 1\n";
    for (pattern, template, want) in [
        (
            "$X.size += $V",
            "$X&.size += $V",
            "a&.size += 1\nb&.size += 1\nc.size ||= 1\nd.size &&= 1\n",
        ),
        (
            "$X&.size += $V",
            "$X.size += $V",
            "a.size += 1\nb.size += 1\nc.size ||= 1\nd.size &&= 1\n",
        ),
        (
            "$X.size ||= $V",
            "$X&.size ||= $V",
            "a.size += 1\nb&.size += 1\nc&.size ||= 1\nd.size &&= 1\n",
        ),
        (
            "$X.size &&= $V",
            "$X&.size &&= $V",
            "a.size += 1\nb&.size += 1\nc.size ||= 1\nd&.size &&= 1\n",
        ),
    ] {
        let dir = files(&[("t.rb", src)]);
        let out = rwr(&["rewrite", pattern, "-r", template, &arg(&dir, "t.rb")]);
        assert_eq!(out.status.code(), Some(0), "{pattern}: {}", stderr(&out));
        let after = std::fs::read_to_string(dir.path().join("t.rb")).expect("read");
        assert_eq!(after, want, "{pattern} -> {template}");
    }
}

/// An endless `def` and its `end` form are different code: a template that
/// changes one into the other is an edit.
#[test]
fn a_template_changes_the_form_of_a_definition() {
    for (pattern, template, src, want) in [
        (
            "def $M; $B; end",
            "def $M = $B",
            "def foo\n  1\nend\n",
            "def foo = 1\n",
        ),
        (
            "def $M = $B",
            "def $M; $B; end",
            "def foo = 1\n",
            "def foo; 1; end\n",
        ),
    ] {
        let dir = files(&[("t.rb", src)]);
        let out = rwr(&["rewrite", pattern, "-r", template, &arg(&dir, "t.rb")]);
        assert_eq!(out.status.code(), Some(0), "{pattern}: {}", stderr(&out));
        let after = std::fs::read_to_string(dir.path().join("t.rb")).expect("read");
        assert_eq!(after, want, "{pattern} -> {template}");
    }

    // An endless body holds one expression; the second would fall out of it.
    let src = "def foo\n  a\n  b\nend\n";
    let dir = files(&[("t.rb", src)]);
    let out = rwr(&[
        "rewrite",
        "def $M; $B; end",
        "-r",
        "def $M = $B",
        &arg(&dir, "t.rb"),
    ]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    let after = std::fs::read_to_string(dir.path().join("t.rb")).expect("read");
    assert_eq!(after, src);
}

/// A site already in the template's form has nothing to change: it is not
/// counted, listed or reformatted, so a check over compliant code passes.
#[test]
fn a_site_already_in_the_templates_form_is_left_alone() {
    for (pattern, template, src) in [
        (
            "def $M($A); $B; end",
            "def $M($A) = $B",
            "class Widget\n  def x(a)=a + 1\nend\n",
        ),
        (
            "def $M($A) = $B",
            "def $M($A); $B; end",
            "class Widget\n  def x(a)\n    a + 1\n  end\nend\n",
        ),
        ("$X.items", "$X::items", "widget::items\n"),
        ("$X.()", "$X.call()", "widget.call()\n"),
    ] {
        let dir = files(&[("t.rb", src)]);
        let out = rwr(&["check", pattern, "-r", template, &arg(&dir, "t.rb")]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{pattern}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let out = rwr(&["rewrite", pattern, "-r", template, "-j", &arg(&dir, "t.rb")]);
        assert_eq!(out.status.code(), Some(0), "{pattern}: {}", stderr(&out));
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
        assert_eq!(v["changed"], serde_json::json!([]), "{pattern}");
        let after = std::fs::read_to_string(dir.path().join("t.rb")).expect("read");
        assert_eq!(after, src, "{pattern} -> {template}");
    }
}

/// `possible-n-plus-one` is a review rule: `check all` runs it without
/// `--unsafe`, reports it with its reason, and does not fail on it.
#[test]
fn the_n_plus_one_candidate_is_reviewed_not_held_back() {
    let dir = files(&[("t.rb", "orders.each { |o| puts o.customer.name }\n")]);
    let out = rwr(&["check", "all", &arg(&dir, "t.rb"), "-j"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    let finding = &doc["findings"][0];
    assert_eq!(finding["rule"], "performance/possible-n-plus-one", "{doc}");
    assert!(
        finding["review"].as_str().is_some_and(|r| !r.is_empty()),
        "{doc}"
    );
}

/// Two spellings of one rule matching one site report it once, in a `.rb`
/// file and in a template alike.
#[test]
fn rules_sharing_an_id_report_a_site_once() {
    let block = "orders.each { |o| puts o.customer.name, o.shipper&.name }";
    for (name, src) in [
        ("t.rb", format!("{block}\n")),
        ("page.html.erb", format!("<p>x</p>\n<% {block} %>\n")),
    ] {
        let dir = files(&[(name, src.as_str())]);
        let out = rwr(&["check", "performance", &arg(&dir, name), "-j"]);
        assert_eq!(out.status.code(), Some(0), "{name}: {}", stderr(&out));
        let doc = json(&out);
        let findings = doc["findings"].as_array().expect("findings");
        assert_eq!(findings.len(), 1, "{name}: {doc}");
    }
}

/// Copies of generated source nested past what a default stack takes, below
/// Prism's own limit, and the targets to run on: one file, which runs on the
/// calling thread, and the directory, which fans out to the workers.
fn deeply_nested(ext: &str, wrap: impl Fn(&str) -> String) -> (tempfile::TempDir, [String; 2]) {
    let depth = 2_000;
    let nested = format!("{}foo(1){}", "(".repeat(depth), ")".repeat(depth));
    let dir = tempfile::tempdir().expect("temp dir");
    for i in 0..8 {
        std::fs::write(dir.path().join(format!("{i}{ext}")), wrap(&nested)).expect("write");
    }
    let targets = [
        arg(&dir, &format!("0{ext}")),
        dir.path().to_str().unwrap().to_string(),
    ];
    (dir, targets)
}

/// Deep nesting is searched, not a stack overflow that aborts the run.
#[test]
fn find_survives_deep_nesting() {
    let (_dir, targets) = deeply_nested(".rb", |s| format!("{s}\n"));
    for (target, matches) in targets.iter().zip([1, 8]) {
        let out = rwr(&["find", "foo($X)", target, "-j"]);
        assert_eq!(out.status.code(), Some(0), "{target}: {}", stderr(&out));
        assert_eq!(json(&out)["matches"].as_array().unwrap().len(), matches);
    }
}

#[test]
fn rewrite_survives_deep_nesting() {
    let (dir, targets) = deeply_nested(".rb", |s| format!("{s}\n"));
    for target in &targets {
        let out = rwr(&["rewrite", "foo($X)", "--replace", "bar($X)", target, "-j"]);
        assert_eq!(out.status.code(), Some(0), "{target}: {}", stderr(&out));
    }
    let written = std::fs::read_to_string(dir.path().join("7.rb")).unwrap();
    assert!(written.contains("bar(1)"), "rewritten");
}

/// Templates parse and search through their own path.
#[test]
fn template_find_survives_deep_nesting() {
    let (_dir, targets) = deeply_nested(".html.erb", |s| format!("<p><%= {s} %></p>\n"));
    for (target, matches) in targets.iter().zip([1, 8]) {
        let out = rwr(&["find", "foo($X)", target, "-j"]);
        assert_eq!(out.status.code(), Some(0), "{target}: {}", stderr(&out));
        assert_eq!(json(&out)["matches"].as_array().unwrap().len(), matches);
    }
}

/// Python shares the workers, in `find` and in a rule.
#[test]
fn python_survives_deep_nesting() {
    let (dir, targets) = deeply_nested(".py", |s| format!("{s}\n"));
    let rule = dir.path().join("rule.yml");
    std::fs::write(&rule, "lang: python\nmatch: foo($X)\nrewrite: bar($X)\n").unwrap();
    for (target, matches) in targets.iter().zip([1, 8]) {
        let out = rwr(&["find", "foo($X)", target, "-j"]);
        assert_eq!(out.status.code(), Some(0), "{target}: {}", stderr(&out));
        assert_eq!(json(&out)["matches"].as_array().unwrap().len(), matches);
    }
    for target in &targets {
        let out = rwr(&["rewrite", rule.to_str().unwrap(), target, "-j"]);
        assert_eq!(out.status.code(), Some(0), "{target}: {}", stderr(&out));
    }
    let written = std::fs::read_to_string(dir.path().join("7.py")).unwrap();
    assert!(written.contains("bar(1)"), "rewritten");
}

/// A reader that stops early (`rwr find ... | head`) ends rwr as it ends
/// `cat`: by SIGPIPE, with no panic.
#[cfg(unix)]
#[test]
fn a_closed_stdout_ends_find_quietly() {
    let dir = files(&[("t.rb", &"foo(1)\n".repeat(20_000))]);
    // The shell makes the pipe: one made here can leak into a child another
    // test thread is spawning, which then holds it open.
    let out = Command::new("bash")
        .args([
            "-c",
            "set -o pipefail; \"$0\" find 'foo($X)' \"$1\" | head -1 >/dev/null",
            env!("CARGO_BIN_EXE_rwr"),
            &arg(&dir, "t.rb"),
        ])
        .output()
        .expect("bash runs");
    assert_eq!(out.status.code(), Some(128 + 13), "{}", stderr(&out));
    assert!(!stderr(&out).contains("panicked"), "{}", stderr(&out));
}
