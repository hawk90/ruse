use super::*;

fn parts() -> Vec<ComPart> {
    parse_comments(DEFAULT_COMMENTS)
}

#[test]
fn default_comments_parse_into_ten_parts() {
    let p = parts();
    assert_eq!(p.len(), 10);
    assert_eq!(p[0].flags, "s1");
    assert_eq!(p[0].text, b"/*");
    assert_eq!(p[9].text, "•".as_bytes());
}

#[test]
fn leader_len_matches_nvim() {
    let p = parts();
    assert_eq!(leader_len(b"// a", &p, false, true).0, 3);
    assert_eq!(leader_len(b"// a", &p, false, false).0, 2);
    assert_eq!(leader_len(b"  # a", &p, false, true).0, 4);
    assert_eq!(leader_len(b"#a", &p, false, true).0, 0, "b: needs a blank");
    assert_eq!(leader_len(b" * b", &p, false, true).0, 3);
    assert_eq!(
        leader_len(b" */", &p, false, true).0,
        3,
        "the end part wins over the middle"
    );
    assert_eq!(leader_len(b"> > a", &p, false, true).0, 4, "n: nests");
    assert_eq!(leader_len(b"x // a", &p, false, true).0, 0);
}

#[test]
fn check_comments_errors() {
    assert!(check_comments(DEFAULT_COMMENTS).is_ok());
    let msg = |s: &str| check_comments(s).unwrap_err().to_string();
    assert_eq!(msg("abc"), "E539: Illegal character <a>");
    assert_eq!(msg(":,"), "E525: Zero length string");
    assert_eq!(msg("b"), "E524: Missing colon");
}

#[test]
fn toggle_comment_round_trips() {
    let out = toggle_comment(&[b"  x", b"    y"], "# %s").unwrap();
    assert_eq!(out, vec![b"  # x".to_vec(), b"  #   y".to_vec()]);
    let back = toggle_comment(&[&out[0], &out[1]], "# %s").unwrap();
    assert_eq!(back, vec![b"  x".to_vec(), b"    y".to_vec()]);
    assert_eq!(
        toggle_comment(&[b"/* x */"], "/*%s*/").unwrap(),
        vec![b" x ".to_vec()]
    );
    assert_eq!(
        toggle_comment(&[b"", b"x"], "# %s").unwrap(),
        vec![b"#".to_vec(), b"# x".to_vec()]
    );
}
