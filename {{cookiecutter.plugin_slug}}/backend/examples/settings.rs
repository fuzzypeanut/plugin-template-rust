//! Run with bash tests/compat.sh using the selected platform SDK.
use fuzzypeanut_sdk::settings::{
    Bounds, Layers, Level, LimitProposal, OverrideLayer, limit_conflict, merge_lists, resolve_limit,
    resolve_override,
};
use serde_json::json;

fn main() {
    // Resolve validated settings for one member in one organization.
    let topics = merge_lists(&Layers {
        server: Some(vec!["announcements".into()]),
        organization: Some(vec!["events".into(), "announcements".into()]),
        personal: Some(vec!["birthdays".into()]),
    });
    assert_eq!(
        json!(topics),
        json!([
            {"value": "announcements", "source": "server"},
            {"value": "events", "source": "organization"},
            {"value": "birthdays", "source": "personal"}
        ])
    );

    let greeting = resolve_override(&Layers {
        server: Some(OverrideLayer { value: json!("Hello"), locked: false }),
        organization: Some(OverrideLayer { value: json!("Welcome"), locked: true }),
        personal: Some(OverrideLayer { value: json!("Hi"), locked: false }),
    });
    assert_eq!(
        json!(greeting),
        json!({"value": "Welcome", "locked": true, "source": "organization"})
    );

    // A tighter limit changes the page size without overwriting the saved choice.
    let saved = 20.0;
    let mut limits = Layers {
        server: Some(Bounds { min: Some(1.0), max: Some(50.0) }),
        organization: Some(Bounds { min: None, max: Some(10.0) }),
        personal: None,
    };
    let page = resolve_limit(&limits, saved).unwrap();
    assert_eq!(page.value, 10.0);
    assert_eq!(page.max_source, Some(Level::Organization));
    limits.organization = None;
    assert_eq!(resolve_limit(&limits, saved).unwrap().value, saved);

    // Check a new write before saving it. Clearing the choice is still allowed.
    let bounds = Bounds { min: page.min, max: page.max };
    let refused = limit_conflict(&bounds, Some(&LimitProposal::Choice(saved))).unwrap();
    assert_eq!(json!(refused), json!({"code": "LIMIT_CONFLICT", "min": 1.0, "max": 10.0}));
    assert_eq!(limit_conflict(&bounds, None).unwrap(), None);
    println!("PASS settings example {topics:?} {greeting:?} {page:?}");
}
