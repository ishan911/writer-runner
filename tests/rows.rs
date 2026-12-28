//! The review table's rules, on the cases Laravel runs too: a copy of bsfg
//! tests/fixtures/writer-page-cases.json, which is the one to change first.

use serde_json::{Value, json};
use writer_runner::config::Config;
use writer_runner::web::batch::time_left;
use writer_runner::web::laravel;
use writer_runner::web::rows::{self, Facts, Limits};

fn limits() -> Limits {
    Limits { target_ai: 10, min_quality: 4, min_tags: 6, min_words: 50, words_ok: 90, meta_min: 120, meta_max: 160 }
}

#[test]
fn clean_and_flagged_as_laravel_says() {
    let file: Value = serde_json::from_str(include_str!("fixtures/writer-page-cases.json")).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() > 10);
    for case in cases {
        let mut c = file["base"].as_object().unwrap().clone();
        c.extend(case["set"].as_object().unwrap().clone());
        let n = |k: &str| c[k].as_u64().unwrap() as usize;
        let f = Facts {
            status: c["status"].as_str().unwrap().into(),
            ai_after: c["ai_after"].as_i64(),
            ai_stale: c["ai_stale"].as_bool().unwrap(),
            banned_hits: c["banned_hits"].as_array().into_iter().flatten().map(|v| v.as_str().unwrap().into()).collect(),
            meta_unique: c["meta_unique"].as_bool().unwrap(),
            quality: c["rating_3"].as_i64(),
            words: n("words"),
            tags: n("on_game") + n("approved") + n("suggested"),
        };
        assert_eq!(rows::problem(&f, &limits()).as_deref(), case["problem"].as_str(), "{}", case["name"]);
        assert_eq!(rows::flagged(&f, &limits()), case["flagged"].as_bool().unwrap(), "{}", case["name"]);
    }
}

#[test]
fn a_failed_meta_says_why() {
    let notes = |m: &str| json!([{"message": "Meta description: It is identical to another meta description."}, {"message": m}, {"message": "Started"}]);
    let ok = "x".repeat(130);
    for (description, note, badge) in [
        ("x".repeat(119), "", "Too short (119)"),
        ("x".repeat(161), "", "Too long (161)"),
        (ok.clone(), "Meta description: It reuses wording from the description text.", "Copies text"),
        (ok.clone(), "Meta description: It is too similar to another game's meta description.", "Too similar"),
        (ok.clone(), "something else", "Duplicate"),
        (" ".into(), "", "Missing"),
    ] {
        assert_eq!(rows::meta_problem(&description, &notes(note), &limits()), badge);
    }
    assert_eq!(rows::meta_problem(&ok, &Value::Null, &limits()), "Check failed");
}

#[test]
fn picture_addresses_are_the_media_librarys() {
    let url = |file: &str, thumb| rows::media_url("https://cdn.example.com/media", 52113, file, thumb);
    assert_eq!(url("a-05_5.webp", true).unwrap(), "https://cdn.example.com/media/52113/conversions/a-05_5-thumb.jpg");
    assert_eq!(url("a-05_5.webp", false).unwrap(), "https://cdn.example.com/media/52113/a-05_5.webp");
    assert_eq!(url("a \"b.png", false).unwrap(), "https://cdn.example.com/media/52113/a%20%22b.png");
    let one = Config { raw: json!({"media": {"disk": "bunny", "url": "https://cdn.example.com/media"}}), path: "test".into() };
    assert_eq!((one.media_base("bunny"), one.media_base("public")), ("https://cdn.example.com/media", ""));
    // A site with pictures in two places.
    let two = Config { raw: json!({"media": {"disks": {"s3": "https://old.example.com", "bunny": "https://new.example.com/dev/media"}}}), path: "test".into() };
    assert_eq!((two.media_base("s3"), two.media_base("bunny"), two.media_base("public")), ("https://old.example.com", "https://new.example.com/dev/media", ""));
    assert_eq!(rows::media_url("", 1, "a.jpg", false), None);
}

#[test]
fn signs_as_laravel_does() {
    // bsfg tests/Feature/DescriptionWriter/WriterPageTest.php holds the same value.
    assert_eq!(
        laravel::sign(&"k".repeat(40), 7, 2_000_000_000, "POST", "/api/writer-page/x", "{\"a\":\"é\"}"),
        "605d14bf2253d84e8ab1ecdfc31104a639a44a02e84391ae40549620a00aa272"
    );
}

#[test]
fn time_left_is_the_slowest_of_its_limits() {
    let t = [60_000, 10_000, 5_000, 15_000];
    let left = |games: &[(usize, i64)], slots, phrasly| time_left(games, t, slots, 100, phrasly);
    assert_eq!(left(&[], 20, 5), 0);
    // One game, or as many as there are slots: one game's own time.
    assert_eq!(left(&[(0, 0)], 20, 5), 90_000);
    assert_eq!(left(&[(0, 0); 20], 20, 5), 90_000);
    // More than slots: they take turns.
    assert_eq!(left(&[(0, 0); 100], 20, 5), 450_000);
    // Phrasly, one at a time, is what 100 games would wait for.
    assert_eq!(left(&[(0, 0); 100], 100, 1), 500_000);
    // Research, twelve at a time.
    assert_eq!(time_left(&[(0, 0); 100], t, 100, 12, 100), 500_000);
    // It goes down while a stage runs, and not to nothing when that is slow.
    assert_eq!(left(&[(0, 40_000), (3, 5_000)], 20, 5), 50_000);
    assert_eq!(left(&[(0, 600_000)], 20, 5), 33_000);
}
