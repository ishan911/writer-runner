//! The providers against a mock server: the retry rule (bsfg
//! spec/writer-runner.md) and the stream parsing.

use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use writer_runner::config::Config;
use writer_runner::providers::openai::{ChatOptions, OpenAi};
use writer_runner::providers::phrasly::{Opts, Phrasly};
use writer_runner::writer::settings::Settings;
use writer_runner::providers::{CallError, StageUsage};

fn cfg(base: &str) -> Config {
    Config {
        raw: json!({
            "version": 1,
            "description_writer": {
                "openai": {"key": "sk-test", "base_url": base, "timeout": 1, "research_timeout": 1, "temperature": null},
                "humanizer": {"phrasly": {"key": "ph", "url": format!("{base}/humanize"), "timeout": 1}}
            }
        }),
        path: PathBuf::new(),
    }
}

fn openai(server: &MockServer) -> OpenAi {
    let mut c = OpenAi::new(reqwest::Client::new(), &cfg(&server.uri()));
    c.retry_base = Duration::from_millis(5);
    c
}

fn opts() -> ChatOptions {
    ChatOptions { model: "gpt-test".into(), json: false, reasoning_effort: "low".into() }
}

fn sse(events: &[Value]) -> ResponseTemplate {
    let mut body = String::new();
    for e in events {
        body.push_str(&format!("data: {e}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

#[tokio::test]
async fn a_stream_is_assembled_and_its_usage_counted() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(sse(&[
            json!({"choices": [{"delta": {"content": "Hello "}}]}),
            json!({"choices": [{"delta": {"content": "world "}, "finish_reason": "stop"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 100, "prompt_tokens_details": {"cached_tokens": 64}, "completion_tokens": 7}}),
        ]))
        .expect(1)
        .mount(&server)
        .await;

    let usage = StageUsage::default();
    let mut seen = vec![];
    let text = openai(&server).chat_stream("sys", "user", &opts(), &usage, |t| seen.push(t.to_string())).await.unwrap();

    assert_eq!(text, "Hello world");
    assert_eq!(seen, vec!["Hello ", "Hello world "]);
    let t = usage.tokens().unwrap();
    assert_eq!((t.prompt, t.cached, t.completion), (100, 64, 7));

    let sent: Value = server.received_requests().await.unwrap()[0].body_json().unwrap();
    assert_eq!(sent["stream"], json!(true));
    assert_eq!(sent["stream_options"], json!({"include_usage": true}));
    assert_eq!(sent["reasoning_effort"], json!("low"));
    assert!(sent.get("temperature").is_none());
}

#[tokio::test]
async fn a_429_is_waited_out_and_counted() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"choices": [{"message": {"content": "ok"}}]})))
        .mount(&server)
        .await;

    let usage = StageUsage::default();
    assert_eq!(openai(&server).chat("s", "u", &opts(), &usage).await.unwrap(), "ok");
    assert_eq!(usage.rate_limited.load(Ordering::Relaxed), 1);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_5xx_gives_up_after_three_tries_with_the_providers_message() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).set_body_json(json!({"error": {"message": "overloaded"}})))
        .mount(&server)
        .await;

    let err = openai(&server).chat("s", "u", &opts(), &StageUsage::default()).await.unwrap_err();
    assert_eq!(err.to_string(), "OpenAI error 503: overloaded");
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn a_timeout_is_never_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(1500)))
        .mount(&server)
        .await;

    let err = openai(&server).chat("s", "u", &opts(), &StageUsage::default()).await.unwrap_err();
    assert!(err.to_string().contains("timed out"), "{err}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_refused_stream_falls_back_to_one_plain_call() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": {"message": "stream not supported"}})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"choices": [{"message": {"content": " plain "}}]})))
        .mount(&server)
        .await;

    let text = openai(&server).chat_stream("s", "u", &opts(), &StageUsage::default(), |_| {}).await.unwrap();
    assert_eq!(text, "plain");
    let second: Value = server.received_requests().await.unwrap()[1].body_json().unwrap();
    assert!(second.get("stream").is_none());
}

#[tokio::test]
async fn a_content_filter_is_a_refusal() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(sse(&[json!({"choices": [{"delta": {}, "finish_reason": "content_filter"}]})]))
        .mount(&server)
        .await;

    let err = openai(&server).chat_stream("s", "u", &opts(), &StageUsage::default(), |_| {}).await.unwrap_err();
    assert!(matches!(err, CallError::Refused(ref m) if m == "The AI provider refused this request."));
}

#[tokio::test]
async fn a_stream_cut_short_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(format!("data: {}\n\n", json!({"choices": [{"delta": {"content": "half"}}]})), "text/event-stream"),
        )
        .mount(&server)
        .await;

    let err = openai(&server).chat_stream("s", "u", &opts(), &StageUsage::default(), |_| {}).await.unwrap_err();
    assert_eq!(err.to_string(), "OpenAI stream ended before the answer was complete.");
}

#[tokio::test]
async fn research_logs_each_search_once_and_takes_the_outermost_object() {
    let server = MockServer::start().await;
    let item = json!({"type": "web_search_call", "action": {"type": "search", "query": "Le Desir game"}});
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(sse(&[
            json!({"type": "response.output_item.added", "item": item}),
            json!({"type": "response.output_item.done", "item": item}),
            json!({"type": "response.output_item.done", "item": {"type": "web_search_call", "action": {"type": "open_page", "url": "https://x.test/a"}}}),
            json!({"type": "response.completed", "response": {
                "usage": {"input_tokens": 50, "output_tokens": 9},
                "output": [{"content": [{"type": "output_text", "text": "Here: {\"found\": true, \"facts\": [\"A {b}\"]} done"}]}]
            }}),
        ]))
        .mount(&server)
        .await;

    let usage = StageUsage::default();
    let mut log = vec![];
    let data = openai(&server).research("gpt-r", "sys", "user", &usage, |l| log.push(l.to_string())).await.unwrap();

    assert_eq!(log, vec!["Searching: Le Desir game", "Reading: https://x.test/a"]);
    assert_eq!(Value::Object(data), json!({"found": true, "facts": ["A {b}"]}));
    assert_eq!(usage.tokens().unwrap().prompt, 50);
}

#[tokio::test]
async fn phrasly_reads_text_and_reports_its_own_error() {
    let server = MockServer::start().await;
    // Phrasly's Text settings go with the mode (bsfg Basecamp 2026-12-22).
    Mock::given(method("POST"))
        .and(path("/humanize"))
        .and(body_json(json!({"text": "text", "mode": "balanced", "sentence_length": "shorter", "cleaner_grammar": true, "proofread": false})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"output": "  Humanized.  "})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/humanize"))
        .respond_with(ResponseTemplate::new(422).set_body_string("too short"))
        .mount(&server)
        .await;

    let mut p = Phrasly::new(reqwest::Client::new(), &cfg(&server.uri()));
    p.retry_base = Duration::from_millis(5);
    let usage = StageUsage::default();
    let o = Opts { mode: "balanced", sentence_length: "shorter", cleaner_grammar: true, proofread: false };
    assert_eq!(p.humanize("text", &o, &usage).await.unwrap(), "Humanized.");
    assert_eq!(p.humanize("text", &o, &usage).await.unwrap_err().to_string(), "Phrasly error 422: too short");
}

#[test]
fn phrasly_settings_come_from_settings_and_key_the_cache_as_laravel_does() {
    let cfg = Config {
        raw: json!({"description_writer": {"defaults": {"phrasly_mode": "balanced", "phrasly_sentence_length": "shorter", "phrasly_cleaner_grammar": true, "phrasly_proofread": true}}}),
        path: "test".into(),
    };
    let s = Settings::new(&cfg, serde_json::Map::new());
    let o = Opts::from(&s);
    // PhraslyHumanizer::cacheTag() with Danny's defaults; the cache is shared.
    assert_eq!((o.cache_tag().as_str(), o.describe().as_str()), ("balanced:shorter:11", "balanced, shorter sentences, cleaner grammar, proofread"));

    let stored = json!({"phrasly_mode": "MAX", "phrasly_sentence_length": "medium", "phrasly_cleaner_grammar": false, "phrasly_proofread": false});
    let o = Opts::from(&Settings::new(&cfg, stored.as_object().unwrap().clone()));
    // An unknown length is shorter, as in PHP.
    assert_eq!((o.cache_tag().as_str(), o.describe().as_str()), ("max:shorter:00", "max, shorter sentences"));
}

#[tokio::test]
async fn research_cut_off_by_the_token_limit_is_tried_again_and_nothing_else_is() {
    let server = MockServer::start().await;
    let cut = |code: &str| sse(&[json!({"type": "error", "error": {"code": code, "message": "Limit 4000000"}})]);
    let done = json!({"type": "response.completed", "response": {"output": [{"content": [{"type": "output_text", "text": "{\"found\": true}"}]}]}});
    let post = || Mock::given(method("POST")).and(path("/responses"));
    post().respond_with(cut("rate_limit_exceeded")).up_to_n_times(2).mount(&server).await;
    post().respond_with(sse(&[done])).up_to_n_times(1).mount(&server).await;
    post().respond_with(cut("server_error")).mount(&server).await;

    let (ai, usage) = (openai(&server), StageUsage::default());
    assert!(ai.research("m", "s", "u", &usage, |_| ()).await.is_ok());
    assert_eq!(usage.rate_limited.load(Ordering::Relaxed), 2);
    // It may have been billed, and may fail the same way again.
    let e = ai.research("m", "s", "u", &usage, |_| ()).await.unwrap_err();
    assert_eq!(e.to_string(), "OpenAI research failed: server_error: Limit 4000000");
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}
