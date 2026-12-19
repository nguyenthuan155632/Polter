//! Behavior checks; expected values come from Foundation on macOS unless noted.

use polter_json::{
    compare_keys, object, parse, parse_object, parse_with, to_string, to_string_with, Number,
    Object, ParseErrorKind, ParseOptions, Value, WriteError, WriteOptions, MAX_DEPTH,
};

fn roundtrip(input: &str) -> Option<String> {
    let v = parse(format!("[{input}]").as_bytes()).ok()?;
    let s = to_string(&v).ok()?;
    Some(s[1..s.len() - 1].to_owned())
}

fn exact_int(input: &str) -> Option<i64> {
    parse(format!("[{input}]").as_bytes()).ok()?.as_array()?[0].as_i64()
}

#[test]
fn high_precision_literals_become_decimals() {
    let cases: &[(&str, Option<&str>)] = &[
        ("3.0000000000000000001", Some("3.0000000000000000001")),
        ("1.0000000000000000", Some("1")),
        ("1.00000000000000000", Some("1")),
        ("12345678901234567.5", Some("12345678901234567.5")),
        ("0.123456789012345678", Some("0.123456789012345678")),
        ("0.12345678901234567", Some("0.12345678901234566")),
        ("1.2345678901234567e5", Some("123456.78901234567")),
        ("1.23456789012345678e5", Some("123456.789012345678")),
        ("1e19", Some("1e+19")),
        ("10000000000000000000000", Some("10000000000000000000000")),
        ("99999999999999999999", Some("99999999999999999999")),
        (
            "123456789012345678901234567890123456789",
            Some("123456789012345678901234567890123456789"),
        ),
        (
            "1234567890123456789012345678901234567890",
            Some("1234567890123456789012345678901234567890"),
        ),
        (
            "0.00000000000000000000000000001",
            Some("0.00000000000000000000000000001"),
        ),
        ("2.50000000000000000", Some("2.5")),
        ("0.300000000000000044", Some("0.300000000000000044")),
        ("-0.00000000000000000000", Some("0")),
        ("100000000000000000000.0", Some("100000000000000000000")),
        ("18446744073709551616.0", Some("18446744073709551616")),
        (
            "1234567890123456789012345678901234567890123",
            Some("1234567890123456789012345678901234567890000"),
        ),
        (
            "123456789012345678e120",
            Some("123456789012345678000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000"),
        ),
        ("123456789012345678e-140", None),
        ("123456789012345678e200", None),
        ("0.000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001234567890123456789", None),
        ("12345678901234567890.123", Some("12345678901234567890.123")),
        ("-123456789012345678.90", Some("-123456789012345678.9")),
        ("1234567890123456789e-5", Some("12345678901234.56789")),
        (
            "9999999999999999999999999999999999999999",
            Some("9999999999999999999999999999999999999900"),
        ),
        (
            "1.23456789012345678901234567890123456789012345",
            Some("1.23456789012345678901234567890123456789"),
        ),
        ("1e128", Some("1.0000000000000001e+128")),
        ("1e127", Some("9.9999999999999995e+126")),
        ("1e-130", Some("1.0000000000000001e-130")),
        ("4.9e-324", Some("4.9406564584124654e-324")),
        ("1.10", Some("1.1000000000000001")),
    ];
    for (input, expected) in cases {
        assert_eq!(roundtrip(input).as_deref(), *expected, "{input}");
    }
}

#[test]
fn exact_integer_reads_follow_nsnumber() {
    assert_eq!(exact_int("7444"), Some(7444));
    assert_eq!(exact_int("7444.0"), Some(7444));
    assert_eq!(exact_int("1e2"), Some(100));
    assert_eq!(exact_int("-0.0"), Some(0));
    assert_eq!(exact_int("1.5"), None);
    assert_eq!(exact_int("true"), None);
    assert_eq!(exact_int("9223372036854775807"), Some(i64::MAX));
    assert_eq!(exact_int("-9223372036854775808"), Some(i64::MIN));
    assert_eq!(exact_int("9223372036854775808"), None);
    assert_eq!(exact_int("18446744073709551615"), None);
    assert_eq!(exact_int("-9223372036854775809"), None);
    assert_eq!(exact_int("1e19"), None);
    assert_eq!(exact_int("-0.000000000000000000"), Some(0));
    assert_eq!(
        exact_int("-123456789012345678.90"),
        Some(-123456789012345678)
    );
    assert_eq!(exact_int("12345678901234567890.123"), None);
    assert_eq!(exact_int("1234567890123456789e-5"), None);
    assert_eq!(
        exact_int("1234567890123456789012345678901234567890123"),
        None
    );
}

#[test]
fn negative_overflow_is_kept_as_infinity() {
    let v = parse(b"[-1e400, -1.8e308]").unwrap();
    let a = v.as_array().unwrap();
    assert_eq!(a[0].as_f64(), Some(f64::NEG_INFINITY));
    assert_eq!(a[1].as_f64(), Some(f64::NEG_INFINITY));
    assert_eq!(to_string(&v), Err(WriteError::NonFiniteNumber));
    assert!(parse(b"[1e400]").is_err());
    assert!(parse(b"[1.8e308]").is_err());
}

#[test]
fn non_finite_and_top_level_scalars_are_write_errors() {
    let nan = Value::Array(vec![Value::from(f64::NAN)]);
    assert_eq!(to_string(&nan), Err(WriteError::NonFiniteNumber));
    assert_eq!(to_string(&Value::from(1)), Err(WriteError::InvalidTopLevel));
    let frag = WriteOptions {
        fragments_allowed: true,
        ..WriteOptions::default()
    };
    assert_eq!(
        to_string_with(&Value::from("a/b"), frag).unwrap(),
        r#""a\/b""#
    );
}

#[test]
fn depth_limit() {
    let nest = |n: usize, inner: &str| "[".repeat(n) + inner + &"]".repeat(n);
    assert!(parse(nest(MAX_DEPTH, "").as_bytes()).is_ok());
    assert_eq!(
        parse(nest(MAX_DEPTH + 1, "").as_bytes()).unwrap_err().kind,
        ParseErrorKind::TooDeep
    );
    let objs = |n: usize| "{\"a\":".repeat(n) + "1" + &"}".repeat(n);
    assert!(parse(objs(512).as_bytes()).is_ok());
    assert!(parse(objs(513).as_bytes()).is_err());
    assert!(parse(nest(512, "1").as_bytes()).is_ok());
    assert!(parse(nest(513, "1").as_bytes()).is_err());
}

#[test]
fn fragments() {
    assert_eq!(
        parse(b"1").unwrap_err().kind,
        ParseErrorKind::FragmentNotAllowed
    );
    let opts = ParseOptions {
        fragments_allowed: true,
    };
    assert_eq!(parse_with(b"1", opts).unwrap(), Value::from(1));
    assert_eq!(parse_with(b" \"x\" ", opts).unwrap(), Value::from("x"));
}

#[test]
fn duplicate_keys_keep_first() {
    let o = parse_object(br#"{"a":1,"b":2,"a":3}"#).unwrap();
    assert_eq!(o.int("a"), Some(1));
    assert_eq!(o.keys().collect::<Vec<_>>(), ["a", "b"]);
}

#[test]
fn duplicate_keys_keep_first_in_a_long_object() {
    let mut text = String::from("{");
    for i in 0..5000 {
        text.push_str(&format!("\"k{i}\":{i},"));
    }
    text.push_str("\"k7\":-1,\"k4999\":-1}");
    let o = parse_object(text.as_bytes()).unwrap();
    assert_eq!(o.len(), 5000);
    assert_eq!(o.int("k7"), Some(7));
    assert_eq!(o.int("k4999"), Some(4999));
    assert_eq!(
        o.keys().next().map(|k| k.to_string()),
        Some("k0".to_string())
    );
}

#[test]
fn parse_object_rejects_arrays_and_garbage() {
    assert!(parse_object(b"[]").is_none());
    assert!(parse_object(b"").is_none());
    assert!(parse_object(b"{} {}").is_none());
    assert!(parse_object(b"{}").is_some());
}

#[test]
fn insertion_order_is_kept_by_default() {
    let o = object! {
        "z" => 1,
        "a" => "x/y",
        "m" => Value::Array(vec![]),
        "b" => Object::new(),
        "n" => Value::Null,
    };
    let v = Value::Object(o);
    assert_eq!(
        to_string(&v).unwrap(),
        r#"{"z":1,"a":"x\/y","m":[],"b":{},"n":null}"#
    );
    let pretty = WriteOptions {
        pretty: true,
        ..WriteOptions::default()
    };
    assert_eq!(
        to_string_with(&v, pretty).unwrap(),
        "{\n  \"z\" : 1,\n  \"a\" : \"x\\/y\",\n  \"m\" : [\n\n  ],\n  \"b\" : {\n\n  },\n  \"n\" : null\n}"
    );
}

#[test]
fn insert_replaces_in_place_and_remove_keeps_order() {
    let mut o = object! { "a" => 1, "b" => 2, "c" => 3 };
    assert_eq!(o.insert("b", 20), Some(Value::from(2)));
    assert_eq!(o.remove("a"), Some(Value::from(1)));
    o.insert("a", true);
    assert_eq!(
        to_string(&Value::Object(o)).unwrap(),
        r#"{"b":20,"c":3,"a":true}"#
    );
}

#[test]
fn typed_accessors_are_strict_about_types() {
    let o = parse_object(
        br#"{"b":true,"i":1,"d":2.5,"s":"x","n":null,"sa":["a","b"],"mixed":["a",1],"oa":[{},{"k":1}],"ob":[{},2]}"#,
    )
    .unwrap();
    assert_eq!(o.bool("b"), Some(true));
    assert_eq!(o.bool("i"), None);
    assert_eq!(o.int("b"), None);
    assert_eq!(o.int("i"), Some(1));
    assert_eq!(o.int("d"), None);
    assert_eq!(o.double("i"), Some(1.0));
    assert_eq!(o.double("b"), None);
    assert_eq!(o.str("s"), Some("x"));
    assert_eq!(o.str("i"), None);
    assert_eq!(
        o.string_array("sa"),
        Some(vec!["a".to_owned(), "b".to_owned()])
    );
    assert_eq!(o.string_array("mixed"), None);
    assert_eq!(o.object_array("oa").map(|v| v.len()), Some(2));
    assert!(o.object_array("ob").is_none());

    assert_eq!(o.opt_bool("missing"), Ok(None));
    assert_eq!(o.opt_bool("n"), Ok(None));
    assert_eq!(o.opt_bool("b"), Ok(Some(true)));
    assert_eq!(o.opt_bool("i").unwrap_err().message(), "Invalid i.");
    assert_eq!(o.opt_int("i"), Ok(Some(1)));
    assert_eq!(o.opt_int("d").unwrap_err().message(), "Invalid d.");
    assert_eq!(o.opt_string("s"), Ok(Some("x".to_owned())));
    assert_eq!(o.opt_string("i").unwrap_err().message(), "Invalid i.");
}

#[test]
fn integer_kinds_print_as_integers() {
    let v = Value::Array(vec![
        Value::from(u64::MAX),
        Value::from(i64::MIN),
        Value::from(7444u16),
        Value::Number(Number::Float(7444.0)),
    ]);
    assert_eq!(
        to_string(&v).unwrap(),
        "[18446744073709551615,-9223372036854775808,7444,7444]"
    );
}

#[test]
fn latin1_key_order() {
    // Order observed from Foundation `.sortedKeys`.
    let expected = [
        "ab", "Ab", "àb", "Àb", "ae", "AE", "æ", "Æ", "af", "c", "ç", "d", "e", "E", "é", "É", "è",
        "ê", "ë", "f", "i", "I", "n", "ñ", "o", "ö", "ø", "p", "ss", "ß", "u", "ü", "v", "y", "ÿ",
        "z",
    ];
    let mut keys: Vec<&str> = expected.iter().rev().copied().collect();
    keys.sort_by(|a, b| compare_keys(a, b));
    assert_eq!(keys, expected);
}
