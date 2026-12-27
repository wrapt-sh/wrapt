//! The import rules of plan D6: first match wins, steps 1 to 4 and 6 to 8.

use wrapt_meetings::rules::{
    CalendarFacts, Decision, Invitee, KeywordAction, KeywordRule, ManualDecision, OptOutAction,
    RuleInputs, RuleSettings, SeriesRules, decide,
};
use wrapt_meetings_api::{DecisionReason as R, RecordDecision as D, SeriesImportMode};

fn settings() -> RuleSettings {
    RuleSettings {
        opt_out_markers: vec!["[no-record]".into(), "#norecord".into()],
        opt_out_action: OptOutAction::Private,
        import_hosted_by_others: true,
        keywords: Vec::new(),
    }
}

fn keyword(word: &str, action: KeywordAction) -> KeywordRule {
    KeywordRule {
        keyword: word.to_owned(),
        action,
    }
}

fn series(mode: SeriesImportMode, one_on_one_standard: bool) -> SeriesRules {
    SeriesRules {
        import_mode: mode,
        one_on_one_standard,
    }
}

fn two() -> Vec<bool> {
    vec![true, false]
}

/// A plain meeting: three humans, one external, hosted by us, no calendar data.
fn base() -> RuleInputs {
    RuleInputs {
        manual: None,
        title: Some("Growth sync".into()),
        description: None,
        humans_internal: vec![true, true, false],
        hosted_by_us: true,
        calendar: None,
        series: SeriesRules::default(),
        settings: settings(),
    }
}

fn cal(private: bool, invitees: Vec<Invitee>) -> Option<CalendarFacts> {
    Some(CalendarFacts {
        private,
        opt_out_marker: false,
        invitees,
    })
}

fn inv(internal: bool, declined: bool) -> Invitee {
    Invitee { internal, declined }
}

fn out(decision: D, reason: Option<R>) -> Decision {
    Decision { decision, reason }
}

#[test]
fn a_plain_meeting_is_imported() {
    assert_eq!(decide(&base()), out(D::Import, None));
}

#[test]
fn manual_decisions_win_over_everything() {
    let mut i = base();
    i.manual = Some(ManualDecision::ManualSkip);
    i.title = Some("[no-record] private".into());
    i.calendar = cal(true, vec![]);
    assert_eq!(decide(&i), out(D::Skip, Some(R::ManualSkip)));
    i.manual = Some(ManualDecision::Objection);
    assert_eq!(decide(&i), out(D::Skip, Some(R::Objection)));
}

#[test]
fn a_private_calendar_event_imports_private() {
    let mut i = base();
    i.calendar = cal(true, vec![inv(true, false)]);
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::PrivateEvent)));
    // Step 2 beats the marker (3) and the 1:1 rule (4).
    i.title = Some("#norecord".into());
    i.humans_internal = vec![true, true];
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::PrivateEvent)));
}

#[test]
fn missing_calendar_data_never_fires_steps_two_and_six() {
    let mut i = base();
    i.calendar = None;
    assert_eq!(decide(&i), out(D::Import, None));
    // A calendar event without internal invitees cannot make "all internal invitees declined".
    i.calendar = cal(false, vec![inv(false, true)]);
    assert_eq!(decide(&i), out(D::Import, None));
    i.calendar = cal(false, vec![]);
    assert_eq!(decide(&i), out(D::Import, None));
}

#[test]
fn opt_out_markers_match_title_and_description_ignoring_case() {
    for (title, description) in [
        (Some("Hiring debrief [NO-RECORD]"), None),
        (Some("Hiring debrief"), Some("please #NoRecord this one")),
        (None, Some("x [no-record] y")),
    ] {
        let mut i = base();
        i.title = title.map(str::to_owned);
        i.description = description.map(str::to_owned);
        assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::OptOutMarker)));
        i.settings.opt_out_action = OptOutAction::Skip;
        assert_eq!(decide(&i), out(D::Skip, Some(R::OptOutMarker)));
    }
}

#[test]
fn blank_markers_and_unmarked_text_do_not_match() {
    let mut i = base();
    i.settings.opt_out_markers = vec![String::new(), "  ".into()];
    i.title = Some("anything".into());
    assert_eq!(decide(&i), out(D::Import, None));
    i.settings.opt_out_markers = vec![];
    assert_eq!(decide(&i), out(D::Import, None));
    i.settings.opt_out_markers = vec!["[no-record]".into()];
    i.title = Some("record this".into());
    assert_eq!(decide(&i), out(D::Import, None));
}

#[test]
fn an_internal_one_on_one_imports_private_but_not_with_a_third_or_an_external() {
    let mut i = base();
    i.humans_internal = vec![true, true];
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::OneOnOne)));
    i.humans_internal = vec![true, true, true];
    assert_eq!(decide(&i), out(D::Import, None));
    i.humans_internal = two();
    assert_eq!(decide(&i), out(D::Import, None));
    i.humans_internal = vec![true];
    assert_eq!(decide(&i), out(D::Import, None));
}

#[test]
fn when_every_internal_invitee_declined_the_meeting_is_skipped() {
    let mut i = base();
    i.calendar = cal(
        false,
        vec![inv(true, true), inv(true, true), inv(false, false)],
    );
    assert_eq!(decide(&i), out(D::Skip, Some(R::Declined)));
    i.calendar = cal(false, vec![inv(true, true), inv(true, false)]);
    assert_eq!(decide(&i), out(D::Import, None));
}

#[test]
fn the_one_on_one_rule_comes_before_the_declined_rule() {
    let mut i = base();
    i.humans_internal = vec![true, true];
    i.calendar = cal(false, vec![inv(true, true), inv(true, true)]);
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::OneOnOne)));
}

#[test]
fn hosted_by_others_depends_on_the_setting() {
    let mut i = base();
    i.hosted_by_us = false;
    assert_eq!(decide(&i), out(D::Import, None));
    i.settings.import_hosted_by_others = false;
    assert_eq!(decide(&i), out(D::Skip, Some(R::HostedByOthers)));
    // Earlier steps still win.
    i.calendar = cal(true, vec![]);
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::PrivateEvent)));
}

#[test]
fn keyword_rule_private_and_skip_case_insensitive_whole_word() {
    let mut i = base();
    i.settings.keywords = vec![
        keyword("Salary", KeywordAction::Private),
        keyword("Layoff", KeywordAction::Skip),
        keyword("performance review", KeywordAction::Private),
    ];
    // Case does not matter; the title and the description are both read.
    i.title = Some("Q4 SALARY planning".into());
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::KeywordRule)));
    i.title = Some("Sync".into());
    i.description = Some("About the layoff plan".into());
    assert_eq!(decide(&i), out(D::Skip, Some(R::KeywordRule)));
    i.description = None;
    i.title = Some("Performance Review: Ben".into());
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::KeywordRule)));
    // Punctuation around the word is a boundary.
    i.title = Some("(salary)".into());
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::KeywordRule)));
    // Whole words only.
    for title in ["Salaryman club", "Unsalaried", "Overlayoffs", "Performance"] {
        i.title = Some(title.into());
        assert_eq!(decide(&i), out(D::Import, None), "{title}");
    }
    // The first listed keyword that matches decides.
    i.title = Some("layoff and salary".into());
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::KeywordRule)));
    // Blank keywords match nothing.
    i.settings.keywords = vec![keyword("  ", KeywordAction::Skip)];
    assert_eq!(decide(&i), out(D::Import, None));
}

#[test]
fn keyword_rule_comes_after_the_marker_and_the_one_on_one_and_before_declined() {
    let mut i = base();
    i.settings.keywords = vec![keyword("HR", KeywordAction::Skip)];
    i.title = Some("HR sync [no-record]".into());
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::OptOutMarker)));
    i.title = Some("HR sync".into());
    i.humans_internal = vec![true, true];
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::OneOnOne)));
    i.humans_internal = vec![true, true, true];
    i.calendar = cal(false, vec![inv(true, true)]);
    assert_eq!(decide(&i), out(D::Skip, Some(R::KeywordRule)));
    i.hosted_by_us = false;
    i.settings.import_hosted_by_others = false;
    assert_eq!(decide(&i), out(D::Skip, Some(R::KeywordRule)));
}

#[test]
fn series_import_mode_skip_and_private_step1() {
    let mut i = base();
    i.series = series(SeriesImportMode::Skip, false);
    assert_eq!(decide(&i), out(D::Skip, Some(R::SeriesRule)));
    i.series = series(SeriesImportMode::Private, false);
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::SeriesRule)));
    // Step 1 comes before the private-event rule and everything else.
    i.calendar = cal(true, vec![]);
    i.title = Some("#norecord".into());
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::SeriesRule)));
    i.series = series(SeriesImportMode::Skip, false);
    assert_eq!(decide(&i), out(D::Skip, Some(R::SeriesRule)));
    // The default mode changes nothing.
    i.series = series(SeriesImportMode::Default, false);
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::PrivateEvent)));
}

#[test]
fn series_one_on_one_standard_skips_step4() {
    let mut i = base();
    i.humans_internal = vec![true, true];
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::OneOnOne)));
    i.series = series(SeriesImportMode::Default, true);
    assert_eq!(decide(&i), out(D::Import, None));
    // The other steps still apply to a standard one-to-one.
    i.settings.keywords = vec![keyword("salary", KeywordAction::Private)];
    i.title = Some("Salary".into());
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::KeywordRule)));
    i.title = Some("Growth sync".into());
    i.calendar = cal(true, vec![]);
    assert_eq!(decide(&i), out(D::ImportPrivate, Some(R::PrivateEvent)));
}

#[test]
fn manual_occurrence_decision_still_wins() {
    let mut i = base();
    i.series = series(SeriesImportMode::Private, false);
    i.manual = Some(ManualDecision::ManualSkip);
    assert_eq!(decide(&i), out(D::Skip, Some(R::ManualSkip)));
    i.series = series(SeriesImportMode::Skip, false);
    i.manual = Some(ManualDecision::Objection);
    assert_eq!(decide(&i), out(D::Skip, Some(R::Objection)));
}
