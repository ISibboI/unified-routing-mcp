use std::path::PathBuf;
use unified_routing_mcp::{
    avoid::{Entry, add_at, list_at, remove_at},
    core::{Error, Provider},
};

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("avoid-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir.join("sub").join("avoid.toml")
}
fn entry(line: &str, operator: Option<&str>, reason: &str) -> Entry {
    Entry {
        line: Some(line.into()),
        operator: operator.map(Into::into),
        reason: reason.into(),
        ..Default::default()
    }
}

#[test]
fn add_creates_the_file_and_rejects_bad_entries() {
    let path = temp("create");
    let v = add_at(&path, entry(" OB11 ", Some("OnniBus"), " No pram space ")).unwrap();
    assert_eq!(v["added"]["number"], 1);
    assert_eq!(v["added"]["line"], "OB11");
    assert_eq!(v["added"]["reason"], "No pram space");
    let dup = add_at(&path, entry("ob11", Some("onnibus"), "again")).unwrap_err();
    assert!(
        dup.to_string().contains("already avoided as entry 1"),
        "{dup}"
    );
    // The same line for another provider only is a different entry.
    let mut other = entry("OB11", Some("OnniBus"), "x");
    other.provider = Some(Provider::Transitous);
    assert_eq!(add_at(&path, other).unwrap()["added"]["number"], 2);
    assert!(matches!(
        add_at(&path, entry("1", None, " ")),
        Err(Error::InvalidInput(_))
    ));
    let nothing = Entry {
        reason: "x".into(),
        ..Default::default()
    };
    assert!(matches!(
        add_at(&path, nothing),
        Err(Error::InvalidInput(_))
    ));
    assert_eq!(
        list_at(&path).unwrap()["avoided"].as_array().unwrap().len(),
        2
    );
}

#[test]
fn edits_keep_comments_and_numbers_follow_the_file() {
    let path = temp("comments");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "# My avoid list\n[[avoid]]\nline = \"650\" # coach\nreason = \"pram\"\n\n[[avoid]]\nreason = \"no matcher\"\n\n[[avoid]]\nline = \"7\"\nreason = \"slow\"\n",
    )
    .unwrap();
    let v = list_at(&path).unwrap();
    let numbers: Vec<_> = v["avoided"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["number"].clone())
        .collect();
    assert_eq!(numbers, [1, 3]);
    assert!(v["problems"][0].as_str().unwrap().contains("entry 2"));

    add_at(&path, entry("9", None, "detour")).unwrap();
    let v = remove_at(&path, 3).unwrap();
    assert_eq!(v["removed"]["line"], "7");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("# My avoid list") && text.contains("# coach"),
        "{text}"
    );
    assert!(!text.contains("\"7\"") && text.contains("\"9\""), "{text}");
    // The invalid entry can be removed by its number too.
    remove_at(&path, 2).unwrap();
    assert!(list_at(&path).unwrap().get("problems").is_none());
    assert!(matches!(remove_at(&path, 5), Err(Error::InvalidInput(_))));
}

#[test]
fn a_broken_file_is_left_alone() {
    let path = temp("broken");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "[[avoid]]\nline = OB11\n").unwrap();
    let e = add_at(&path, entry("1", None, "x")).unwrap_err();
    assert!(e.to_string().contains("not valid TOML"), "{e}");
    assert!(remove_at(&path, 1).is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "[[avoid]]\nline = OB11\n"
    );
    assert!(
        list_at(&path).unwrap()["problems"][0]
            .as_str()
            .unwrap()
            .contains("could not be read")
    );
    assert_eq!(
        list_at(&temp("missing")).unwrap()["avoided"],
        serde_json::json!([])
    );
}
