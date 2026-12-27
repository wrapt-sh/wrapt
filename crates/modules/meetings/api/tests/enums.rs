//! Wire strings of the Meetings vocabulary match the database CHECK values.

use wrapt_meetings_api::{
    DecisionReason, InsightsState, MeetingCategory, MeetingKind, MeetingVisibility, RecordDecision,
    SpeakerRule,
};

#[test]
fn every_value_round_trips_through_its_wire_string_and_serde() {
    macro_rules! check {
        ($t:ty) => {
            for v in <$t>::ALL {
                assert_eq!(<$t>::parse(v.as_str()), Some(*v));
                let json = serde_json::to_string(v).unwrap();
                assert_eq!(json, format!("\"{}\"", v.as_str()));
                assert_eq!(serde_json::from_str::<$t>(&json).unwrap(), *v);
            }
            assert_eq!(<$t>::parse("nope"), None);
        };
    }
    check!(RecordDecision);
    check!(DecisionReason);
    check!(MeetingVisibility);
    check!(MeetingKind);
    check!(MeetingCategory);
    check!(InsightsState);
    check!(SpeakerRule);
}

#[test]
fn the_strings_the_schema_accepts() {
    let reasons: Vec<_> = DecisionReason::ALL.iter().map(|r| r.as_str()).collect();
    assert_eq!(
        reasons,
        [
            "private_event",
            "opt_out_marker",
            "one_on_one",
            "manual_skip",
            "declined",
            "objection",
            "hosted_by_others",
            "keyword_rule",
            "series_rule"
        ]
    );
    assert_eq!(InsightsState::WaitingEuRoute.as_str(), "waiting_eu_route");
}

#[test]
fn event_payloads_say_unknown_for_the_crm_relationship_categories() {
    use wrapt_meetings_api::MeetingCategory;
    use wrapt_meetings_api::events::EventMeetingCategory;
    for category in MeetingCategory::ALL {
        let event = serde_json::to_value(EventMeetingCategory::from(*category)).unwrap();
        let expected = match category {
            MeetingCategory::Customer
            | MeetingCategory::Prospect
            | MeetingCategory::Partner
            | MeetingCategory::Vendor
            | MeetingCategory::Investor
            | MeetingCategory::Other => "unknown",
            other => other.as_str(),
        };
        assert_eq!(event, expected, "{category}");
    }
}
