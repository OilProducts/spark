use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;
use spark_storage::{
    append_jsonl, read_json, read_jsonl, write_json_atomic, JsonLinesOptions, JsonWriteOptions,
    StorageError,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DemoDocument {
    schema_version: u8,
    name: String,
    enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct JournalRecord {
    sequence: u64,
    label: String,
}

struct FailingSerialize;

impl Serialize for FailingSerialize {
    fn serialize<S>(&self, _serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        Err(serde::ser::Error::custom(
            "intentional serialization failure",
        ))
    }
}

#[test]
fn json_helpers_round_trip_typed_records_and_generic_values() {
    let temp = tempfile::tempdir().expect("tempdir");
    let document_path = temp.path().join("nested/demo.json");
    let value_path = temp.path().join("value.json");
    let document = DemoDocument {
        schema_version: 1,
        name: "demo".to_string(),
        enabled: true,
    };

    write_json_atomic(&document_path, &document, JsonWriteOptions::default()).expect("write json");
    let loaded: DemoDocument = read_json(&document_path).expect("read typed json");
    assert_eq!(loaded, document);

    let value = json!({
        "schema_version": 1,
        "name": "generic",
        "items": [{"id": "first"}]
    });
    write_json_atomic(&value_path, &value, JsonWriteOptions::default()).expect("write value json");
    let loaded: serde_json::Value = read_json(&value_path).expect("read value json");
    assert_eq!(loaded, value);
}

#[test]
fn jsonl_helpers_preserve_append_order_and_parse_policy() {
    let temp = tempfile::tempdir().expect("tempdir");
    let journal_path = temp.path().join("events/journal.jsonl");
    let first = JournalRecord {
        sequence: 1,
        label: "first".to_string(),
    };
    let second = JournalRecord {
        sequence: 2,
        label: "second".to_string(),
    };

    append_jsonl(&journal_path, &first).expect("append first");
    append_jsonl(&journal_path, &second).expect("append second");
    let records: Vec<JournalRecord> =
        read_jsonl(&journal_path, JsonLinesOptions::strict()).expect("read jsonl");
    assert_eq!(records, vec![first.clone(), second.clone()]);

    std::fs::write(
        &journal_path,
        "{\"sequence\":1,\"label\":\"first\"}\n\n{\"sequence\":2,\"label\":\"second\"}\n",
    )
    .expect("write blank line fixture");
    let tolerant: Vec<JournalRecord> =
        read_jsonl(&journal_path, JsonLinesOptions::allow_blank_lines())
            .expect("read blank-line tolerant jsonl");
    assert_eq!(tolerant, vec![first, second]);

    let error =
        read_jsonl::<JournalRecord>(&journal_path, JsonLinesOptions::strict()).expect_err("strict");
    assert!(matches!(error, StorageError::JsonlLine { line: 2, .. }));

    std::fs::write(
        &journal_path,
        "{\"sequence\":1,\"label\":\"first\"}\nnot-json\n",
    )
    .expect("write invalid line");
    let error = read_jsonl::<JournalRecord>(&journal_path, JsonLinesOptions::strict())
        .expect_err("invalid");
    assert!(matches!(error, StorageError::JsonlLine { line: 2, .. }));
}

#[test]
fn atomic_document_writes_preserve_destination_when_serialization_fails() {
    let temp = tempfile::tempdir().expect("tempdir");
    let json_path = temp.path().join("state.json");
    std::fs::write(&json_path, "{\"original\":true}\n").expect("seed json");

    let json_error = write_json_atomic(&json_path, &FailingSerialize, JsonWriteOptions::default())
        .expect_err("json serialization");
    assert!(matches!(json_error, StorageError::JsonWrite { .. }));
    assert_eq!(
        std::fs::read_to_string(&json_path).expect("json after failure"),
        "{\"original\":true}\n"
    );
}

#[test]
fn append_helpers_preserve_existing_records_when_serialization_fails() {
    let temp = tempfile::tempdir().expect("tempdir");
    let journal_path = temp.path().join("journal.jsonl");
    let existing = JournalRecord {
        sequence: 1,
        label: "existing".to_string(),
    };
    append_jsonl(&journal_path, &existing).expect("append existing");

    let error = append_jsonl(&journal_path, &FailingSerialize).expect_err("append failure");
    assert!(matches!(error, StorageError::JsonWrite { .. }));

    let records: Vec<JournalRecord> =
        read_jsonl(&journal_path, JsonLinesOptions::strict()).expect("read after failure");
    assert_eq!(records, vec![existing]);
}
