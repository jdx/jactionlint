use super::*;

fn is_sorted<T>(table: &[(&str, T)]) -> bool {
    table.windows(2).all(|w| w[0].0 < w[1].0)
}

// TestPopularActionsDataset
#[test]
fn popular_actions_dataset() {
    assert!(!popular_actions().is_empty(), "popular actions data set is empty");
    assert!(is_sorted(popular_actions()), "the specs are not sorted and unique");
    for (spec, meta) in popular_actions() {
        assert!(!meta.name.is_empty(), "action name for {spec} is empty");
        assert!(is_sorted(meta.inputs), "the inputs of {spec} are not sorted and unique");
        assert!(is_sorted(meta.outputs), "the outputs of {spec} are not sorted and unique");
        for (id, i) in meta.inputs {
            assert_eq!(*id, id.to_lowercase(), "input ID {id:?} is not in lower case at {spec:?}");
            assert!(!i.name.is_empty(), "input name is empty at ID {id:?} at {spec:?}");
        }
        for (id, name) in meta.outputs {
            assert_eq!(*id, id.to_lowercase(), "output ID {id:?} is not in lower case at {spec:?}");
            assert!(!name.is_empty(), "output name is empty at ID {id:?} at {spec:?}");
        }
    }
    assert!(outdated_popular_actions().windows(2).all(|w| w[0] < w[1]));
    assert!(is_sorted(popular_action_runtimes()));
}

#[test]
fn lookups() {
    let checkout = popular_action("actions/checkout@v4").expect("actions/checkout@v4");
    assert_eq!(checkout.name, "Checkout");
    let token = checkout.input("token").expect("the input token");
    assert_eq!(token.name, "token");
    assert!(!token.required);
    // The lookups are exact, as the maps of v2: the spec is case sensitive and the caller lower-cases the IDs
    assert!(popular_action("Actions/Checkout@v4").is_none());
    assert!(checkout.input("Token").is_none());
    assert!(popular_action("actions/checkout").is_none());

    let cache = popular_action("actions/cache@v4").expect("actions/cache@v4");
    assert_eq!(cache.output("cache-hit"), Some("cache-hit"));
    assert_eq!(cache.output("nope"), None);

    // A deprecated input keeps its message
    let publish = popular_action("EnricoMi/publish-unit-test-result-action@v2").unwrap();
    let junit = publish.input("junit_files").unwrap();
    assert!(junit.deprecated);
    assert_eq!(junit.deprecation_message, "Use \"files\" option instead.");

    assert!(is_outdated_popular_action("actions/checkout@v2"));
    // Membership only: actions/checkout@v4 is not in the set, yet the runtime it declares was removed, as its doc says
    assert!(!is_outdated_popular_action("actions/checkout@v4"));
    assert_eq!(popular_action_runtime("actions/checkout@v4"), Some("node20"));
    assert!(known_popular_action("actions/checkout@v2"));
    assert!(known_popular_action("actions/checkout@v4"));
    assert!(!known_popular_action("example/unknown@v1"));

    assert_eq!(popular_action_runtime("docker/login-action@v4"), Some("node24"));
    assert_eq!(popular_action_runtime("example/unknown@v1"), None);
}

#[test]
fn skip_flags() {
    assert!(popular_actions().iter().any(|(_, a)| a.skip_inputs));
    assert!(popular_actions().iter().any(|(_, a)| a.skip_outputs));
}
