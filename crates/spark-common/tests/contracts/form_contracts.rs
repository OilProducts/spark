//! Typed form questions: which restricted schemas Spark accepts, and which
//! replies answer them, as every boundary checks them.

use serde_json::{json, Value};
use spark_common::forms::{check_reply, check_schema, reply_labels, reply_summary, FormReply};

fn schema() -> Value {
    json!({
        "type": "object",
        "title": "Details",
        "properties": {
            "name": {"type": "string", "title": "Name", "minLength": 2, "maxLength": 5},
            "code": {"type": "string", "pattern": "^[A-Z]+$"},
            "email": {"type": "string", "format": "email"},
            "site": {"type": "string", "format": "uri"},
            "day": {"type": "string", "format": "date"},
            "at": {"type": "string", "format": "date-time"},
            "color": {"type": "string", "enum": ["red", "green"], "default": "red"},
            "size": {"type": "string", "oneOf": [
                {"const": "s", "title": "Small"},
                {"const": "l", "title": "Large"},
            ]},
            "count": {"type": "integer", "minimum": 0, "maximum": 3},
            "ratio": {"type": "number", "minimum": -1.5, "maximum": 1.5},
            "agree": {"type": "boolean", "default": true},
            "tags": {"type": "array", "items": {"type": "string", "enum": ["a", "b", "c"]}, "maxItems": 2},
            "picks": {"type": "array", "minItems": 1, "items": {"anyOf": [{"const": "x", "title": "Ex"}]}},
        },
        "required": ["name", "count", "agree"],
    })
}

fn accept(content: Value) -> FormReply {
    serde_json::from_value(json!({"action": "accept", "content": content})).unwrap()
}

#[test]
fn every_restricted_field_type_is_supported() {
    assert_eq!(check_schema(&schema()), Ok(()));
    let full = accept(json!({
        "name": "Ann", "code": "AB", "email": "a@b.co", "site": "https://x.test/p",
        "day": "2024-02-29", "at": "2024-02-29T10:00:00Z", "color": "green", "size": "l",
        "count": 3, "ratio": -1.5, "agree": true, "tags": ["a", "c"], "picks": ["x"],
    }));
    assert_eq!(check_reply(&schema(), &full), Ok(()));
}

#[test]
fn zero_false_and_omitted_optional_fields_are_valid_answers() {
    let reply = accept(json!({"name": "Ann", "count": 0, "agree": false, "tags": []}));
    assert_eq!(check_reply(&schema(), &reply), Ok(()));
    assert_eq!(
        serde_json::to_value(&reply).unwrap(),
        json!({"action": "accept", "content": {"name": "Ann", "count": 0, "agree": false, "tags": []}}),
        "values keep their types and omitted fields stay omitted"
    );
    let open = json!({"type": "object", "properties": {"note": {"type": "string"}}});
    assert_eq!(check_reply(&open, &accept(json!({}))), Ok(()));
    let bare: FormReply = serde_json::from_value(json!({"action": "accept"})).unwrap();
    assert_eq!(bare, accept(json!({})), "accept may carry no content");
    assert_eq!(check_reply(&open, &bare), Ok(()));
    let null: FormReply =
        serde_json::from_value(json!({"action": "accept", "content": null})).unwrap();
    assert_eq!(null, bare);
}

#[test]
fn empty_values_answer_fields_that_allow_them() {
    let schema = json!({"type": "object", "properties": {
        "note": {"type": "string"},
        "pick": {"type": "string", "enum": ["", "a"], "default": ""},
        "tags": {"type": "array", "items": {"type": "string", "enum": ["a"]}},
    }, "required": ["note", "pick"]});
    let reply = accept(json!({"note": "", "pick": "", "tags": []}));
    assert_eq!(check_reply(&schema, &reply), Ok(()));
    assert_eq!(
        check_reply(&schema, &accept(json!({"note": "", "pick": ""}))),
        Ok(()),
        "an optional multi-select may still be omitted"
    );
}

#[test]
fn choices_still_meet_the_field_s_string_constraints() {
    let schema = json!({"type": "object", "properties": {
        "pick": {"type": "string", "enum": ["a", "bb"], "minLength": 2},
        "code": {"type": "string", "pattern": "^[A-Z]", "oneOf": [
            {"const": "x1", "title": "X"}, {"const": "Y1", "title": "Y"},
        ]},
        "mail": {"type": "string", "format": "email", "enum": ["nobody", "a@b.co"]},
    }});
    for (field, value, outcome) in [
        ("pick", "a", Err("pick is too short.")),
        ("pick", "bb", Ok(())),
        (
            "code",
            "x1",
            Err("code does not match the required pattern."),
        ),
        ("code", "Y1", Ok(())),
        ("mail", "nobody", Err("mail must be a valid email.")),
        ("mail", "a@b.co", Ok(())),
    ] {
        assert_eq!(
            check_reply(&schema, &accept(json!({ field: value }))),
            outcome.map_err(str::to_string),
            "{field} = {value:?}"
        );
    }
}

#[test]
fn acp_annotations_and_null_keywords_are_supported_as_omitted() {
    let schema = json!({"type": "object", "title": null, "required": null, "_meta": {"k": 1}, "properties": {
        "plan": {"type": "string", "title": null, "enum": null, "minLength": null, "format": null, "default": null, "oneOf": [
            {"const": "free", "title": "Free", "description": "No cost", "_meta": {"k": 1}},
            {"const": "pro", "title": "Pro", "description": null, "_meta": null},
        ]},
        "note": {"type": "string", "pattern": null, "maxLength": null, "oneOf": null, "_meta": null},
        "count": {"type": "integer", "minimum": null, "maximum": 2, "default": null},
        "ok": {"type": "boolean", "default": null},
        "tags": {"type": "array", "minItems": null, "default": null, "items": {
            "type": "string", "enum": ["a"], "_meta": {"k": 1},
        }},
        "picks": {"type": "array", "items": {"anyOf": [{"const": "x", "title": "X", "description": "Ex"}], "_meta": null}},
    }});
    assert_eq!(check_schema(&schema), Ok(()));
    let reply = accept(json!({"plan": "pro", "note": "", "count": -5, "tags": [], "picks": ["x"]}));
    assert_eq!(
        check_reply(&schema, &reply),
        Ok(()),
        "a null keyword constrains nothing"
    );
    for (field, value, reason) in [
        ("plan", json!("team"), "plan must be one of its choices."),
        ("count", json!(3), "count is above its maximum."),
        ("picks", json!(["y"]), "picks must list only its choices."),
    ] {
        assert_eq!(
            check_reply(&schema, &accept(json!({ field: value }))),
            Err(reason.to_string())
        );
    }
}

#[test]
fn integer_bounds_hold_beyond_float_precision() {
    // 2^53 + 1 rounds to the same f64 as 2^53.
    let schema = json!({"type": "object", "properties": {
        "low": {"type": "integer", "minimum": 9_007_199_254_740_993_i64},
        "high": {"type": "integer", "maximum": 9_007_199_254_740_992_i64},
        "wide": {"type": "number", "maximum": 9_007_199_254_740_992.0},
    }});
    for (field, value, outcome) in [
        ("low", 9_007_199_254_740_993_i64, Ok(())),
        (
            "low",
            9_007_199_254_740_992,
            Err("low is below its minimum."),
        ),
        ("high", 9_007_199_254_740_992, Ok(())),
        (
            "high",
            9_007_199_254_740_993,
            Err("high is above its maximum."),
        ),
        ("wide", 9_007_199_254_740_992, Ok(())),
        (
            "wide",
            9_007_199_254_740_993,
            Err("wide is above its maximum."),
        ),
    ] {
        assert_eq!(
            check_reply(&schema, &accept(json!({ field: value }))),
            outcome.map_err(str::to_string),
            "{field} = {value}"
        );
    }
    let reply = accept(json!({"low": 9_007_199_254_740_993_i64}));
    assert_eq!(
        serde_json::to_string(&reply).unwrap(),
        r#"{"action":"accept","content":{"low":9007199254740993}}"#,
        "the reply keeps every digit"
    );
}

#[test]
fn decline_and_cancel_need_no_answers() {
    for (reply, wire) in [
        (FormReply::Decline, json!({"action": "decline"})),
        (FormReply::Cancel, json!({"action": "cancel"})),
    ] {
        assert_eq!(check_reply(&schema(), &reply), Ok(()));
        assert_eq!(serde_json::to_value(&reply).unwrap(), wire);
        assert_eq!(serde_json::from_value::<FormReply>(wire).unwrap(), reply);
    }
    assert!(serde_json::from_value::<FormReply>(json!({"action": "maybe"})).is_err());
}

#[test]
fn invalid_answers_are_refused_with_the_field_named() {
    let base = json!({"name": "Ann", "count": 1, "agree": true});
    for (field, value, reason) in [
        ("name", json!("A"), "Name is too short."),
        ("name", json!("Annabel"), "Name is too long."),
        ("name", json!(7), "Name must be text."),
        (
            "code",
            json!("ab"),
            "code does not match the required pattern.",
        ),
        (
            "email",
            json!("not an email"),
            "email must be a valid email.",
        ),
        ("site", json!("no scheme"), "site must be a valid uri."),
        ("day", json!("2023-02-29"), "day must be a valid date."),
        (
            "at",
            json!("2024-02-29 10:00"),
            "at must be a valid date-time.",
        ),
        ("color", json!("blue"), "color must be one of its choices."),
        ("size", json!("Small"), "size must be one of its choices."),
        ("count", json!(1.5), "count must be a whole number."),
        ("count", json!(4), "count is above its maximum."),
        ("count", json!(-1), "count is below its minimum."),
        ("count", json!("1"), "count must be a whole number."),
        ("ratio", json!(true), "ratio must be a number."),
        ("agree", json!("yes"), "agree must be true or false."),
        ("tags", json!(["d"]), "tags must list only its choices."),
        ("tags", json!(["a", "b", "c"]), "tags has too many choices."),
        ("picks", json!([]), "picks needs more choices."),
        ("other", json!(1), "\"other\" is not a field of this form."),
    ] {
        let mut content = base.clone();
        content[field] = value;
        assert_eq!(
            check_reply(&schema(), &accept(content)),
            Err(reason.to_string()),
            "{field}"
        );
    }
    assert_eq!(
        check_reply(&schema(), &accept(json!({"name": "Ann", "agree": true}))),
        Err("count is required.".to_string())
    );
}

#[test]
fn unsupported_schemas_fail_explicitly() {
    let field = |property: Value| json!({"type": "object", "properties": {"f": property}});
    for (schema, reason) in [
        (json!([]), "the form schema is not an object"),
        (
            json!({"type": "array"}),
            "the form schema is not an object schema",
        ),
        (
            json!({"type": "object", "additionalProperties": false}),
            "\"additionalProperties\"",
        ),
        (field(json!({"type": "object"})), "type \"object\""),
        (
            field(json!({"type": "string", "format": "password"})),
            "format \"password\"",
        ),
        (
            field(json!({"type": "string", "pattern": "(?=a)"})),
            "cannot check",
        ),
        (field(json!({"type": "string", "$ref": "#/x"})), "\"$ref\""),
        (
            field(json!({"type": "array", "items": {"type": "number"}})),
            "malformed \"items\"",
        ),
        (
            field(json!({"type": "integer", "default": 1.5})),
            "malformed \"default\"",
        ),
        (
            field(json!({"type": "boolean", "default": "yes"})),
            "malformed \"default\"",
        ),
        (
            json!({"type": "object", "properties": {}, "required": ["f"]}),
            "not one of its fields",
        ),
        (
            field(
                json!({"type": "array", "items": {"type": "string", "enum": ["a"], "minLength": 1}}),
            ),
            "\"minLength\" in its items",
        ),
        (
            field(
                json!({"type": "array", "items": {"anyOf": [{"const": "a", "title": "A", "enum": ["a"]}], "_meta": null}}),
            ),
            "\"enum\" in a choice",
        ),
        (
            field(
                json!({"type": "array", "items": {"type": "number", "anyOf": [{"const": "a", "title": "A"}]}}),
            ),
            "malformed \"items\"",
        ),
    ] {
        let error = check_schema(&schema).expect_err(&schema.to_string());
        assert!(error.contains(reason), "{error} for {schema}");
        assert!(
            check_reply(&schema, &FormReply::Decline).is_err(),
            "no reply answers {schema}"
        );
    }
}

#[test]
fn a_reply_reads_as_its_labelled_values() {
    let reply = accept(json!({"name": "Ann", "count": 0, "agree": false, "tags": ["a", "b"]}));
    assert_eq!(
        reply_summary(&schema(), &reply),
        "Accepted.\nName: Ann\ncount: 0\nagree: false\ntags: a, b"
    );
    assert_eq!(reply_summary(&schema(), &accept(json!({}))), "Accepted.");
    assert_eq!(reply_summary(&schema(), &FormReply::Decline), "Declined.");
    assert_eq!(reply_summary(&schema(), &FormReply::Cancel), "Cancelled.");
}

#[test]
fn a_reply_names_its_answered_fields_and_selected_choices() {
    let reply = accept(json!({"name": "Ann", "size": "l", "picks": ["x"], "tags": ["a"]}));
    assert_eq!(
        Value::Object(reply_labels(&schema(), &reply)),
        json!({
            "name": {"label": "Name"},
            "size": {"label": "size", "choices": {"l": "Large"}},
            "picks": {"label": "picks", "choices": {"x": "Ex"}},
            "tags": {"label": "tags"},
        })
    );
    let described_schema = json!({
        "type": "object",
        "properties": {
            "confirm": {
                "type": "boolean",
                "title": "Confirm",
                "description": "Ship only the API and skip the CLI."
            },
            "scope": {
                "type": "string",
                "title": "Scope",
                "oneOf": [
                    {"const": "c1", "title": "First", "description": "API route only"},
                    {"const": "c2", "title": "Second", "description": "Full rewrite"}
                ]
            },
            "unused": {
                "type": "string",
                "title": "Unused",
                "description": "Must not appear"
            }
        }
    });
    assert_eq!(
        Value::Object(reply_labels(
            &described_schema,
            &accept(json!({"confirm": true, "scope": "c1"})),
        )),
        json!({
            "confirm": {
                "label": "Confirm",
                "description": "Ship only the API and skip the CLI."
            },
            "scope": {
                "label": "Scope",
                "choices": {
                    "c1": {"title": "First", "description": "API route only"}
                }
            }
        })
    );
    assert!(reply_labels(&schema(), &FormReply::Decline).is_empty());
}

/// Antigravity's `ask_question` shape: numbered questions, each choice or
/// multi-select perhaps with an optional `<id>_other` text companion.
fn numbered_schema() -> Value {
    let choice = |title: &str| json!({"type": "string", "title": title, "enum": ["A", "B"]});
    json!({
        "type": "object",
        "properties": {
            "q1": choice("First?"),
            "q1_other": {"type": "string", "title": "Other"},
            "q2": {"type": "array", "title": "Second?", "items": {"type": "string", "enum": ["X", "Y"]}},
            "q2_other": {"type": "string", "title": "Other"},
            "q10": {"type": "string", "title": "Tenth?", "oneOf": [{"const": "", "title": ""}]},
        },
        "required": ["q10"],
    })
}

#[test]
fn numbered_questions_read_in_question_order_with_their_other_answers() {
    let schema = numbered_schema();
    assert_eq!(check_schema(&schema), Ok(()));
    let reply = accept(json!({"q10": "", "q2_other": "Z", "q2": ["X"], "q1_other": "C"}));
    assert_eq!(check_reply(&schema, &reply), Ok(()));
    assert_eq!(
        reply_summary(&schema, &reply),
        "Accepted.\nOther: C\nSecond?: X\nOther: Z\nTenth?: "
    );
    assert_eq!(
        reply_labels(&schema, &reply).keys().collect::<Vec<_>>(),
        ["q1_other", "q2", "q2_other", "q10"]
    );
    assert_eq!(check_reply(&schema, &accept(json!({"q10": ""}))), Ok(()));

    // One unnumbered field keeps the reply's order.
    let mut mixed = numbered_schema();
    mixed["properties"]["note"] = json!({"type": "string"});
    let reply = accept(json!({"q10": "", "q2": [], "note": "n"}));
    assert_eq!(
        reply_labels(&mixed, &reply).keys().collect::<Vec<_>>(),
        ["q10", "q2", "note"]
    );

    // As does an `_other` field that is not a question's "Other" text, as the form UI shows it.
    let mut notes = numbered_schema();
    notes["properties"]["q2_other"]["title"] = json!("Notes");
    let reply = accept(json!({"q10": "", "q2_other": "n", "q2": []}));
    assert_eq!(
        reply_labels(&notes, &reply).keys().collect::<Vec<_>>(),
        ["q10", "q2_other", "q2"]
    );
    let mut required_other = numbered_schema();
    required_other["required"] = json!(["q10", "q2_other"]);
    assert_eq!(
        reply_labels(&required_other, &reply)
            .keys()
            .collect::<Vec<_>>(),
        ["q10", "q2_other", "q2"]
    );
    let mut empty_enum_other = numbered_schema();
    empty_enum_other["properties"]["q2_other"]["enum"] = json!([]);
    assert_eq!(check_schema(&empty_enum_other), Ok(()));
    assert_eq!(
        reply_labels(&empty_enum_other, &reply)
            .keys()
            .collect::<Vec<_>>(),
        ["q10", "q2_other", "q2"]
    );
    let padded = json!({
        "type": "object",
        "properties": {
            "q01": {"type": "string", "title": "Padded?", "enum": ["A"]},
            "q01_other": {"type": "string", "title": "Other", "enum": null},
            "q1": {"type": "string", "title": "One?", "enum": ["B"]},
            "q1_other": {"type": "string", "title": "Other"},
        }
    });
    let padded_reply = accept(json!({"q1_other": "b", "q01_other": "a", "q1": "B", "q01": "A"}));
    assert_eq!(
        reply_labels(&padded, &padded_reply)
            .keys()
            .collect::<Vec<_>>(),
        ["q01", "q01_other", "q1", "q1_other"]
    );
}
