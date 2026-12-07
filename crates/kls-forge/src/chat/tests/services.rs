//! Discord's gateway, and the replies Teams and Google Chat deliver.

use super::*;
use crate::ingress::PublicBase;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use discord::{Discord, Session as Place};
use hmac::{Hmac, Mac};
use hooks::{Hook, Keys, Outcome, deliver, google_signed, teams_signed};

/// The public half of a key made for these tests and thrown away, and what
/// it signed: the claims of [`token`] for each sender.
const MODULUS: &str = "wlIwfiiUWpCSmLSZu4XY_UG6LkSgQrDarVX_DgmKrOaKBBdJ-FnYOwi0afSRnpwTNtNoMAOyhD4DjI1R\
     n1yHU688czagwwCH_jFl6SATpquiiLAGRZqgLjsVNPeS8b9SM-WuckLKG3efON8uyPmaiBpiI26zkDjh\
     XTuBLWarjnHz_7VcWNExBWxeOvl_DLVAbfd8ixw0SMeyz26382rjdzjIQqOhQB1RH6qX0N3O1CQorJff\
     fDV2dbhz1a_r0VGDv15gjh620BovhhS0ls3z4vt9PM8NhnmdMFMiiiiNhRJyUP2g6i38gK-cp9rcsbaf\
     eIDdv94q79knC-Bcqmk--Q";
const BY_CHAT: &str = "YDbN7hYHHqkQs3Ym_eOgbfvCRMb-SBrL7SNVpoD8Mx_FBQrLKyQxPu5vWdd6H5KbAI0FprRbrVuvdggP\
     BKLcKYgZ2UufH7VIsVr2uv-4p4PhSKQQjH04269so7gFQIhhbpajVLR7WrLX1hbH5pRNebZKzQfKwrNT\
     T3xJODIxVm4PpSQusw5Ls9nbcdGgWC59GGcjjWVvmNWZy42e9xHJzbXGrFpf0yrp0CMas3gU03-qrJm9\
     AvpDn50fgAjDt-wRaeoCeXPF1e8ZcnnL_7GmAOsJx4rU-UWzScFAvD14Y2eYA8IXKIk82JQHtiKMAxkf\
     v-lnzzbl0rROw20bRdrGWw";
const BY_ADDON: &str = "gCmQJ2p1pXgcu9Cc2jIJ0_CnNJpNIEjzjyepwn-9MtEKXuY6Dpd3rfpTtCSiDNC8XlJ6wGMXzNeXJMPL\
     R1sOh2kjcTbPTm8UGJLljG1Z4DAQpNmleBXoqBlGN0CzofTPVse8G-naXjJf3OTUn1FnTELLhvpFnfAb\
     36_nyin8sBNnUhmYmxUjfRI9-Iky73GhtiNmcCrlttRG-Kq2MCpKIWM9YEcWl5uS0QvvER9VjkDERSwN\
     FuaZ6FWYzHhCAIMy3kXQ3cnJJg78rt1cLW7DpUTjcbkO8TwGh4JiE80SyKQr7D4UueKCvRcaUvUYTSVh\
     0Do6r5cbugTG8HJmuZ65zg";
const BY_OTHER: &str = "JcAbtk4ZdUxuifwL1zUkFMlDrujnYokGLYbfj-C3VEy_lsBmKPN4wUcUxcqD36JqueVAf6grSZpDp182\
     CSth9nbCA-A2xhwequoCZeR0qlz2Sw7xN0UZn7VfkVYQ2sd9VyKKEvXvycz4S2kxMJ7ZnWka4ifzlxBg\
     rCPNp7eLJqgaWDcbpRFKSTJ2JpIA4dR6iEn0IyB74G7EOuBV-wTeRpOAi3ssMEj0YFAOaDBqFFkehPgy\
     y_fKM_FfV4KOP29Cq0AdLpTg0lkScjci4Won2fw4QMCnwas9bWJjH4Ks66v1uwUvvQsbbrt_zoSFHhCn\
     VjH1pfZQDXYkOJNgRAlwAA";

const CHAT: &str = "chat@system.gserviceaccount.com";
const ADDON: &str = "service-123@gcp-sa-gsuiteaddons.iam.gserviceaccount.com";
const OTHER: &str = "mallory@evil.iam.gserviceaccount.com";
const AUDIENCE: &str = "https://hooks.example.com/hooks/chat/google_chat";

fn token(email: &str, sig: &str) -> String {
    let head = r#"{"alg":"RS256","kid":"k1","typ":"JWT"}"#;
    let claims = format!(
        r#"{{"aud":"{AUDIENCE}","email":"{email}","email_verified":true,"exp":4102444800,"iat":1700000000,"iss":"https://accounts.google.com"}}"#
    );
    let b = |s: &str| URL_SAFE_NO_PAD.encode(s);
    format!("{}.{}.{sig}", b(head), b(&claims))
}

fn google_keys() -> Value {
    json!({ "keys": [{ "kid": "k1", "kty": "RSA", "n": MODULUS, "e": "AQAB" }] })
}

fn base() -> PublicBase {
    PublicBase::parse("https://hooks.example.com").unwrap()
}

/// A service that records (path and query, body) and answers with `reply`.
async fn service(
    reply: impl Fn(&str, usize) -> Value + Clone + Send + Sync + 'static,
) -> (String, Posts) {
    let posts: Posts = Default::default();
    let seen = posts.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri, body: String| async move {
        let mut p = seen.lock().unwrap();
        let body = serde_json::from_str(&body).unwrap_or_default();
        p.push((uri.to_string(), body));
        axum::Json(reply(uri.path(), p.len()))
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (at, posts)
}

async fn settings_for(core: &Core, app: &str, channel: &str, people: &str) -> Config {
    for (k, v) in [
        (settings::CHAT_REPLIES, "on"),
        (settings::CHAT_APP, app),
        (settings::CHAT_CHANNEL, channel),
        (settings::CHAT_PEOPLE, people),
    ] {
        core.store().set_setting(k, v).await.unwrap();
    }
    Config::wanted(core).await.unwrap().unwrap()
}

#[test]
fn discord_text_is_literal_and_only_people_are_heard() {
    let e = discord::escape("**hi** @everyone <@1>\nAdded to https://github.com/a_b/c-d/issues/1");
    assert_eq!(
        e,
        "\\*\\*hi\\*\\* \\@everyone \\<\\@1\\>\nAdded to https://github.com/a_b/c-d/issues/1"
    );
    assert!(discord::escape(&"*".repeat(3000)).chars().count() <= 2000);
    let m = json!({ "id": "9", "channel_id": "5", "type": 0, "content": "yes",
                    "author": { "id": "1" } });
    assert_eq!(discord::reply(&m).unwrap().thread, "5");
    for (k, v) in [
        ("webhook_id", json!("3")),
        ("type", json!(7)),
        ("author", json!({ "id": "1", "bot": true })),
    ] {
        let mut no = m.clone();
        no[k] = v;
        assert_eq!(discord::reply(&no), None, "{k}");
    }
}

#[tokio::test]
async fn discord_answers_and_resumes_where_it_dropped() {
    let (svc, _gh, _dir) = setup().await;
    let core = svc.core().clone();
    let cfg = settings_for(&core, "discord", "77", "1=Ana").await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = format!("ws://{}", l.local_addr().unwrap());
    let g = gateway.clone();
    let (at, posts) = service(move |path, n| match path {
        "/gateway/bot" => json!({ "url": g }),
        _ => json!({ "id": format!("50{n}") }),
    })
    .await;
    let api = Arc::new(Discord::new(&at, SecretString::new("tok")).unwrap());
    asks(&core, "").await;
    post_question(&core, &cfg, api.as_ref()).await.unwrap();
    {
        let p = posts.lock().unwrap();
        assert_eq!(p[0].0, "/channels/77/messages");
        assert_eq!(p[0].1["allowed_mentions"], json!({ "parse": [] }));
        assert_eq!(p[1].0, "/channels/77/messages/501/threads");
        assert_eq!(p[1].1["name"], "Question in acme/api");
    }
    let connect = |mut place: Place| {
        let (svc, cfg, api) = (svc.clone(), cfg.clone(), api.clone());
        tokio::spawn(async move {
            let r = discord::run(&svc, &cfg, &api, &mut place, &mut String::new()).await;
            (r.map_err(|e| format!("{e:#}")), place)
        })
    };
    let text = |v: Value| Message::Text(v.to_string().into());
    let hello = json!({ "op": 10, "d": { "heartbeat_interval": 100 } });
    // The next frame that is not a heartbeat; heartbeats are acknowledged.
    macro_rules! next {
        ($ws:expr, $beat:expr) => {
            loop {
                let m = $ws.next().await.unwrap().unwrap();
                let v: Value = serde_json::from_str(m.to_text().unwrap()).unwrap();
                if v["op"] == 1 {
                    $ws.send(text(json!({ "op": 11 }))).await.unwrap();
                }
                if (v["op"] == 1) == $beat {
                    break v;
                }
            }
        };
    }

    let client = connect(Place::default());
    let mut ws = tokio_tungstenite::accept_async(l.accept().await.unwrap().0)
        .await
        .unwrap();
    ws.send(text(hello.clone())).await.unwrap();
    let id = next!(ws, false);
    assert_eq!((&id["op"], &id["d"]["token"]), (&json!(2), &json!("tok")));
    assert_eq!(id["d"]["intents"], 33280);
    let ready = json!({ "session_id": "se", "resume_gateway_url": gateway });
    ws.send(text(json!({ "op": 0, "s": 1, "t": "READY", "d": ready })))
        .await
        .unwrap();
    let m = json!({ "id": "900", "channel_id": "501", "type": 0, "content": "Allow once",
                    "author": { "id": "1" } });
    ws.send(text(
        json!({ "op": 0, "s": 2, "t": "MESSAGE_CREATE", "d": m }),
    ))
    .await
    .unwrap();
    while next!(ws, true)["d"] != 2 {}
    assert_eq!(answers(&core).await.len(), 1);
    let last = posts.lock().unwrap().last().unwrap().clone();
    assert_eq!(last.0, "/channels/501/messages");
    assert_eq!(last.1["content"], "Answered.");
    ws.send(text(json!({ "op": 7 }))).await.unwrap();
    let (r, place) = client.await.unwrap();
    assert_eq!((r, place.seq), (Ok(()), Some(2)));

    let client = connect(place);
    let mut ws = tokio_tungstenite::accept_async(l.accept().await.unwrap().0)
        .await
        .unwrap();
    ws.send(text(hello)).await.unwrap();
    let re = next!(ws, false);
    assert_eq!(
        re,
        json!({ "op": 6, "d": { "token": "tok", "session_id": "se", "seq": 2 } })
    );
    // Closes that would only repeat say what to do.
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
    let f = CloseFrame {
        code: CloseCode::from(4014),
        reason: "".into(),
    };
    ws.send(Message::Close(Some(f))).await.unwrap();
    let (r, place) = client.await.unwrap();
    assert!(r.unwrap_err().contains("Message Content intent"));
    assert_eq!(place, Place::default());
}

const KEY: &[u8] = b"0123456789abcdef0123456789abcdef";

fn teams_auth(body: &str) -> String {
    let mut m = Hmac::<sha2::Sha256>::new_from_slice(KEY).unwrap();
    m.update(body.as_bytes());
    format!("HMAC {}", STANDARD.encode(m.finalize().into_bytes()))
}

#[test]
fn codes_are_found_however_they_are_typed() {
    for t in ["ABC234 yes", "abc234: yes", " [ABC234]\nyes"] {
        let want = Some(("ABC234".to_string(), "yes".to_string()));
        assert_eq!(hooks::coded(t), want, "{t}");
    }
    for t in ["", "yes", "ABC10O no", "ABC2345 no"] {
        assert_eq!(hooks::coded(t), None, "{t}");
    }
    let body = "x";
    let k = [SecretString::new(STANDARD.encode(KEY))];
    assert!(teams_signed(&k, &teams_auth(body), b"x"));
    assert!(!teams_signed(&k, &teams_auth(body), b"y"));
    assert!(!teams_signed(&k, "HMAC ", b"x"));
    assert!(!teams_signed(&[], &teams_auth(body), b"x"));
    assert!(!teams_signed(
        &[SecretString::new("")],
        &teams_auth(body),
        b"x"
    ));
}

#[tokio::test]
async fn a_teams_reply_names_the_code_and_is_signed() {
    let (svc, gh, _dir) = setup().await;
    let core = svc.core();
    let cfg = settings_for(core, "teams", "ops", "29:1a_b=Ana").await;
    let fields = [
        (
            "url".to_string(),
            SecretString::new("https://teams.example/hook"),
        ),
        (
            "securityToken".to_string(),
            SecretString::new(STANDARD.encode(KEY)),
        ),
    ];
    kls_core::vault::connectors::put(core, "teams", "ops", "", &fields, "test")
        .await
        .unwrap();
    let (at, posts) = service(|_, _| json!({})).await;
    let api = Hook::new(App::Teams, core, Some(SecretString::new(at))).unwrap();
    asks(core, ISSUE).await;
    post_question(core, &cfg, &api).await.unwrap();
    let t = core.store().chat_thread_of_ask("teams", "s1", "a1").await;
    let code = t.unwrap().unwrap().thread;
    {
        let p = posts.lock().unwrap();
        let card = &p[0].1["attachments"][0]["content"]["body"];
        let first = card[0]["inlines"][0]["text"].as_str().unwrap();
        assert_eq!(first, format!("[{code}] Question in acme/api"));
        assert!(p[1].1.to_string().contains(ISSUE));
    }
    let says = |from: &str, id: &str, text: &str| {
        json!({ "type": "message", "id": id, "text": format!("<at>Kel</at>&nbsp;{text}"),
                "from": { "id": from, "aadObjectId": "guid" }, "conversation": { "id": "c" } })
        .to_string()
    };
    let keys = Keys::default();
    let public = base();
    let send = async |body: &str, auth: &str| {
        deliver(&svc, &public, &keys, "teams", auth, body.as_bytes())
            .await
            .unwrap()
    };
    let text = |o: Outcome| match o {
        Outcome::Answer(v) => v["text"].as_str().unwrap().to_string(),
        o => panic!("{o:?}"),
    };
    let good = says("29:1a_b", "1", &format!("<p>{code} Allow once</p>"));
    assert_eq!(send(&good, &teams_auth("other")).await, Outcome::Unproven);
    let b = says("29:zz", "2", &format!("{code} Allow once"));
    assert_eq!(text(send(&b, &teams_auth(&b)).await), "Not used.");
    let b = says("29:1a_b", "3", "Allow once");
    assert!(text(send(&b, &teams_auth(&b)).await).contains("code"));
    core.set_factory_stopped(true, "test").await.unwrap();
    assert_eq!(send(&good, &teams_auth(&good)).await, Outcome::Stopped);
    core.set_factory_stopped(false, "").await.unwrap();
    assert!(answers(core).await.is_empty());

    assert_eq!(text(send(&good, &teams_auth(&good)).await), "Answered.");
    // Captured and sent again.
    assert_eq!(text(send(&good, &teams_auth(&good)).await), "Not used.");
    assert_eq!(
        (answers(core).await.len(), gh.count("POST", COMMENTS)),
        (1, 1)
    );
    // Another service's endpoint is not there.
    let o = deliver(&svc, &public, &keys, "google_chat", "", b"{}").await;
    assert_eq!(o.unwrap(), Outcome::Unknown);
}

#[test]
fn only_google_chat_is_believed() {
    let now = 1_800_000_000_000;
    let check = |t: &str, aud: &str, now: i64| google_signed(&google_keys(), t, aud, now);
    let good = token(CHAT, BY_CHAT);
    check(&good, AUDIENCE, now).unwrap();
    check(&token(ADDON, BY_ADDON), AUDIENCE, now).unwrap();
    for (t, aud, now, why) in [
        (
            token(OTHER, BY_OTHER),
            AUDIENCE,
            now,
            "not from Google Chat",
        ),
        (token(CHAT, BY_OTHER), AUDIENCE, now, "does not match"),
        (
            good.clone(),
            "https://other.example/x",
            now,
            "another address",
        ),
        (good.clone(), AUDIENCE, 4_200_000_000_000, "out of date"),
        (good.clone(), AUDIENCE, 1_600_000_000_000, "out of date"),
        ("a.b".into(), AUDIENCE, now, "not a token"),
    ] {
        let e = format!("{:#}", check(&t, aud, now).unwrap_err());
        assert!(e.contains(why), "{e}");
    }
    let none = json!({ "alg": "none", "kid": "k1" }).to_string();
    let rest = good.split_once('.').unwrap().1;
    let t = format!("{}.{rest}", URL_SAFE_NO_PAD.encode(none));
    assert!(check(&t, AUDIENCE, now).is_err());
}

#[tokio::test]
async fn a_google_chat_reply_is_known_by_its_thread_or_the_code() {
    let (svc, _gh, _dir) = setup().await;
    let core = svc.core();
    let cfg = settings_for(core, "google_chat", "ops", "users/1=Ana").await;
    let (at, posts) = service(
        |_, n| json!({ "name": format!("m{n}"), "thread": { "name": "spaces/S/threads/T" } }),
    )
    .await;
    let url = SecretString::new(format!("{at}/v1/spaces/S/messages?key=k&token=t"));
    let api = Hook::new(App::GoogleChat, core, Some(url)).unwrap();
    asks(core, ISSUE).await;
    post_question(core, &cfg, &api).await.unwrap();
    let t = core
        .store()
        .chat_thread_of_ask("google_chat", "s1", "a1")
        .await;
    let code = t.unwrap().unwrap().thread;
    {
        let p = posts.lock().unwrap();
        assert!(
            p[0].0
                .ends_with("&messageReplyOption=REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD")
        );
        assert!(!p[0].1["text"].as_str().unwrap().contains("<migrate>"));
        assert_eq!(p[0].1["thread"]["threadKey"], code.as_str());
        assert_eq!(p[1].1["thread"]["threadKey"], code.as_str());
    }
    let keys = Keys::holding(google_keys());
    let public = base();
    let send = async |v: Value, t: String| {
        let auth = format!("Bearer {t}");
        let body = v.to_string();
        deliver(&svc, &public, &keys, "google_chat", &auth, body.as_bytes())
            .await
            .unwrap()
    };
    let msg = |id: &str, user: &str, thread: &str, text: &str| {
        json!({ "name": id, "argumentText": format!(" {text}"), "thread": { "name": thread },
                "sender": { "name": user, "type": "HUMAN" } })
    };
    let classic = |m: Value| json!({ "type": "MESSAGE", "message": m });
    let here = "spaces/S/threads/T";
    let yes = classic(msg("a", "users/1", here, "Allow once"));
    let o = send(yes.clone(), token(OTHER, BY_OTHER)).await;
    assert_eq!(o, Outcome::Unproven);
    let o = send(
        classic(msg("b", "users/9", here, "Allow once")),
        token(CHAT, BY_CHAT),
    )
    .await;
    assert_eq!(o, Outcome::Answer(json!({})));
    assert!(answers(core).await.is_empty());
    let o = send(yes, token(CHAT, BY_CHAT)).await;
    assert_eq!(o, Outcome::Answer(json!({ "text": "Answered." })));
    assert_eq!(answers(core).await.len(), 1);

    // An add-on's event, in another thread with the code.
    let up = ExtrasUpdate::default();
    core.session_extras_apply("n1", "s1", up).await.unwrap();
    let m = msg(
        "c",
        "users/1",
        "spaces/S/threads/U",
        &format!("{code} and the docs"),
    );
    let v =
        json!({ "chat": { "user": { "name": "users/1" }, "messagePayload": { "message": m } } });
    let Outcome::Answer(v) = send(v, token(ADDON, BY_ADDON)).await else {
        panic!()
    };
    let m = &v["hostAppDataAction"]["chatDataAction"]["createMessageAction"]["message"];
    assert_eq!(m["text"], format!("Added to {ISSUE}#c55"));
}

/// The listener's own route, and what it needs.
#[tokio::test]
async fn the_listener_takes_chat_only_over_https() {
    use axum::http::Request;
    let (svc, _gh, _dir) = setup().await;
    settings_for(svc.core(), "google_chat", "ops", "users/1=Ana").await;
    for (public, want) in [
        ("https://hooks.example.com", 401),
        ("http://203.0.113.7:7480", 404),
    ] {
        svc.core()
            .store()
            .set_setting(settings::INGRESS_PUBLIC, public)
            .await
            .unwrap();
        let cfg = crate::ingress::Config::load(svc.core()).await.unwrap();
        let r = crate::ingress::Receiver::new(svc.clone(), cfg, vec![7; 32].into());
        let req = Request::post("/hooks/chat/google_chat")
            .body(axum::body::Body::from("{}"))
            .unwrap();
        let res = tower::ServiceExt::oneshot(r.router(), req).await.unwrap();
        assert_eq!(res.status().as_u16(), want, "{public}");
    }
    let cfg = Config::wanted(svc.core()).await.unwrap().unwrap();
    let e = hooks::watch(svc.core(), &cfg, &mut String::new()).await;
    assert!(format!("{:#}", e.unwrap_err()).contains("turned on"));
}
