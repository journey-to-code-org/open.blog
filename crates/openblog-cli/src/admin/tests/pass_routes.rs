//! Signing in with a pass (ADR 0436): a good pass makes the account and a session; a bad,
//! used or borrowed one gets nothing; a pass never opens an account that has a password; and
//! where a pass is the only way in, no name and password is checked at all.

use super::*;
use crate::passes;

const KEY: &[u8] = b"0123456789abcdef0123456789abcdef-test-key";
const NOW: u64 = 1_800_000_000;

fn pass_for(user: &str, id: &str) -> String {
    passes::sign(KEY, "localhost", user, id, NOW + 60)
}

fn enter_with(f: &Fixture, pass: &str) -> Response {
    secured(enter(
        &f.state,
        &req("GET", &format!("/admin/enter?pass={pass}")),
        Some(KEY),
        NOW,
    ))
}

fn header<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn set_passes(f: &Fixture, passes: Json) {
    let path = f.dir.join("openblog.json");
    let mut config: Json = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    config["admin"]["passes"] = passes;
    fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
}

fn session_of(f: &Fixture, cookie: &str) -> Response {
    let mut r = req("GET", "/admin/api/session");
    r.headers.insert("cookie".into(), cookie.into());
    handle(&f.state, &r)
}

#[test]
fn a_good_pass_makes_the_account_and_signs_it_in_once() {
    let f = fixture("pass-good");
    let pass = pass_for("dale-elk", "pass-good-0000000001");
    let resp = enter_with(&f, &pass);
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let cookie = header(&resp, "Set-Cookie").unwrap().to_string();
    assert!(
        cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Strict")
            && cookie.contains("Path=/admin"),
        "{cookie}"
    );
    // The page is this site's own and moves on to Studio, so the Strict cookie is sent; the
    // address that held the pass is never passed on or kept.
    let page = String::from_utf8_lossy(&resp.body).to_string();
    assert!(
        page.contains("http-equiv=\"refresh\" content=\"0; url=/admin/studio/\""),
        "{page}"
    );
    assert!(!page.contains(&pass));
    assert_eq!(header(&resp, "Referrer-Policy"), Some("no-referrer"));
    assert_eq!(header(&resp, "Cache-Control"), Some("no-store"));

    let token = cookie.split(';').next().unwrap();
    let session = session_of(&f, token);
    assert_eq!(session.status, 200);
    let body: Json = serde_json::from_slice(&session.body).unwrap();
    assert_eq!(body["user"], "dale-elk");

    let users = Users::load(&f.dir.join(".openblog/users.json")).unwrap();
    let dale = users.find("dale-elk").unwrap();
    assert!(dale.is_pass() && !dale.is_co_writer());
    assert!(dale.hash.starts_with(auth::PASS_MARKER));

    // The same pass a second time is refused, and starts nothing.
    let again = enter_with(&f, &pass);
    assert_eq!(again.status, 403);
    assert!(header(&again, "Set-Cookie").is_none());

    // A second visit with a new pass is the same account, not a second one.
    assert_eq!(
        enter_with(&f, &pass_for("dale-elk", "pass-good-0000000002")).status,
        200
    );
    let users = Users::load(&f.dir.join(".openblog/users.json")).unwrap();
    assert_eq!(
        users.users.iter().filter(|u| u.name == "dale-elk").count(),
        1
    );
}

#[test]
fn a_pass_account_has_no_password_and_ends_when_it_is_removed() {
    let f = fixture("pass-account");
    let resp = enter_with(&f, &pass_for("dale-elk", "pass-account-0000001"));
    let token = header(&resp, "Set-Cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    // Nothing typed as a password signs a pass account in, its own marker included.
    let marker = Users::load(&f.dir.join(".openblog/users.json"))
        .unwrap()
        .find("dale-elk")
        .unwrap()
        .hash
        .clone();
    for password in ["correct horse battery", marker.as_str(), ""] {
        let login = handle(
            &f.state,
            &json_req(
                "POST",
                "/admin/api/login",
                json!({ "username": "dale-elk", "password": password }),
            ),
        );
        assert_eq!(login.status, 401, "{password}");
    }

    let path = f.dir.join(".openblog/users.json");
    let mut users = Users::load(&path).unwrap();
    assert!(users.remove("dale-elk"));
    users.save(&path).unwrap();
    assert_eq!(
        session_of(&f, &token).status,
        401,
        "removing the account ends its session"
    );
}

#[test]
fn a_pass_never_opens_an_account_that_has_its_own_sign_in() {
    let f = fixture("pass-owner");
    // `mikey` signs in with a password. A pass naming him gets nothing.
    let resp = enter_with(&f, &pass_for("mikey", "pass-owner-00000001"));
    assert_eq!(resp.status, 403);
    assert!(header(&resp, "Set-Cookie").is_none());
    let users = Users::load(&f.dir.join(".openblog/users.json")).unwrap();
    assert!(!users.find("mikey").unwrap().is_pass());
}

#[test]
fn a_pass_that_is_wrong_in_any_way_gets_the_same_answer_and_no_session() {
    let f = fixture("pass-bad");
    let other_key = b"another-key-another-key-another-key-0000";
    let refused = [
        String::new(),
        "not-a-pass".to_string(),
        passes::sign(
            other_key,
            "localhost",
            "dale-elk",
            "pass-bad-000000001",
            NOW + 60,
        ),
        passes::sign(
            KEY,
            "elsewhere.example.com",
            "dale-elk",
            "pass-bad-000000002",
            NOW + 60,
        ),
        passes::sign(KEY, "localhost", "dale-elk", "pass-bad-000000003", NOW - 60),
        passes::sign(
            KEY,
            "localhost",
            "dale-elk",
            "pass-bad-000000004",
            NOW + 86_400,
        ),
    ];
    let mut bodies = BTreeSet::new();
    for pass in &refused {
        // A new client address each time, so this is about the pass and not the limit.
        let mut r = req("GET", &format!("/admin/enter?pass={pass}"));
        r.peer = format!("10.0.1.{}", bodies.len() + 1);
        let resp = secured(enter(&f.state, &r, Some(KEY), NOW));
        assert_eq!(resp.status, 403, "{pass}");
        assert!(header(&resp, "Set-Cookie").is_none());
        bodies.insert(resp.body.clone());
    }
    assert_eq!(bodies.len(), 1, "every refusal reads the same");
    assert!(Users::load(&f.dir.join(".openblog/users.json"))
        .unwrap()
        .find("dale-elk")
        .is_none());
}

#[test]
fn guessing_at_passes_from_one_place_is_limited() {
    let f = fixture("pass-limit");
    let mut last = 0;
    for _ in 0..=auth::MAX_FAILURES {
        let mut r = req("GET", "/admin/enter?pass=not-a-pass");
        r.peer = "10.0.2.9".into();
        last = secured(enter(&f.state, &r, Some(KEY), NOW)).status;
    }
    assert_eq!(last, 429);
}

#[test]
fn with_no_key_passes_are_off_and_the_address_opens_studio() {
    let f = fixture("pass-off");
    let resp = secured(enter(
        &f.state,
        &req(
            "GET",
            &format!(
                "/admin/enter?pass={}",
                pass_for("dale-elk", "pass-off-0000000001")
            ),
        ),
        None,
        NOW,
    ));
    assert_eq!(resp.status, 302);
    assert_eq!(header(&resp, "Location"), Some("/admin/studio/"));
    assert!(header(&resp, "Set-Cookie").is_none());

    // By default a name and password is how you sign in, and nowhere else is named.
    let ways = handle(&f.state, &req("GET", "/admin/api/sign-in"));
    assert_eq!(ways.status, 200);
    let body: Json = serde_json::from_slice(&ways.body).unwrap();
    assert_eq!(
        body,
        json!({ "password": true, "from": null, "fromName": "" })
    );
}

#[test]
fn where_a_pass_is_the_only_way_in_no_password_is_checked() {
    let f = fixture("pass-only");
    set_passes(
        &f,
        json!({ "from": "https://hq.example.com/portal", "fromName": "your Example portal", "only": true }),
    );
    // The right name and password, refused all the same.
    let login = handle(
        &f.state,
        &json_req(
            "POST",
            "/admin/api/login",
            json!({ "username": "mikey", "password": "correct horse battery" }),
        ),
    );
    assert_eq!(login.status, 403);
    let body: Json = serde_json::from_slice(&login.body).unwrap();
    assert_eq!(body["code"], "passes-only");
    assert!(header(&login, "Set-Cookie").is_none());

    let ways = handle(&f.state, &req("GET", "/admin/api/sign-in"));
    let body: Json = serde_json::from_slice(&ways.body).unwrap();
    assert_eq!(
        body,
        json!({ "password": false, "from": "https://hq.example.com/portal", "fromName": "your Example portal" })
    );

    // A pass still works, and a refused one says where to go back to.
    assert_eq!(
        enter_with(&f, &pass_for("dale-elk", "pass-only-000000001")).status,
        200
    );
    let refused = enter_with(&f, "not-a-pass");
    let page = String::from_utf8_lossy(&refused.body).to_string();
    assert!(
        page.contains("href=\"https://hq.example.com/portal\""),
        "{page}"
    );
    assert!(page.contains("your Example portal"));
}

#[test]
fn where_people_come_from_is_shown_only_as_a_plain_https_address() {
    let f = fixture("pass-from");
    for from in [
        "http://hq.example.com/",
        "javascript:alert(1)",
        "https://hq.example.com/\"><script>",
        "hq.example.com",
    ] {
        set_passes(&f, json!({ "from": from, "fromName": "x", "only": true }));
        let ways = handle(&f.state, &req("GET", "/admin/api/sign-in"));
        let body: Json = serde_json::from_slice(&ways.body).unwrap();
        assert_eq!(body["from"], Json::Null, "{from}");
    }
}

// A pass checked with the other system's public key (ADR 0437).

fn public_keys_serving(set: Vec<u8>) -> passes::PublicKeys {
    let keys = passes::PublicKeys::new(
        "https://hq.example.com/keys.json".into(),
        Box::new(move |_| Ok(set.clone())),
    );
    keys.refresh(NOW).unwrap();
    keys
}

fn enter_v2(
    f: &Fixture,
    pass: &str,
    key: Option<&[u8]>,
    public: Option<&passes::PublicKeys>,
) -> Response {
    secured(enter_with_keys(
        &f.state,
        &req("GET", &format!("/admin/enter?pass={pass}")),
        key,
        public,
        NOW,
    ))
}

#[test]
fn a_v2_pass_signs_in_with_no_shared_key_on_the_server() {
    let f = fixture("pass-v2-good");
    let (pair, set) = passes::test_key(7, "hq-1");
    let keys = public_keys_serving(set);
    let pass = passes::sign_v2(
        &pair,
        "hq-1",
        "localhost",
        "dale-elk",
        "pass-v2-00000000001",
        NOW + 60,
    );
    let resp = enter_v2(&f, &pass, None, Some(&keys));
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let cookie = header(&resp, "Set-Cookie").unwrap().to_string();
    let session = session_of(&f, cookie.split(';').next().unwrap());
    let body: Json = serde_json::from_slice(&session.body).unwrap();
    assert_eq!(body["user"], "dale-elk");
    // Taken once, as any pass.
    assert_eq!(enter_v2(&f, &pass, None, Some(&keys)).status, 403);
}

#[test]
fn each_kind_of_pass_needs_its_own_way_to_be_checked() {
    let f = fixture("pass-v2-kinds");
    let (pair, set) = passes::test_key(7, "hq-1");
    let keys = public_keys_serving(set);
    let v2 = passes::sign_v2(
        &pair,
        "hq-1",
        "localhost",
        "dale-elk",
        "pass-v2-kinds-000001",
        NOW + 60,
    );
    let v1 = pass_for("dale-elk", "pass-v1-kinds-000001");
    // Only the shared key: a v2 pass is refused, with the same page as any refusal.
    let refused = enter_v2(&f, &v2, Some(KEY), None);
    assert_eq!(refused.status, 403);
    assert!(String::from_utf8_lossy(&refused.body).contains("That link no longer works"));
    // Only public keys: a v1 pass is refused.
    assert_eq!(enter_v2(&f, &v1, None, Some(&keys)).status, 403);
    // Both: each is checked its own way, so a site can move from one to the other.
    assert_eq!(enter_v2(&f, &v1, Some(KEY), Some(&keys)).status, 200);
    let v2_again = passes::sign_v2(
        &pair,
        "hq-1",
        "localhost",
        "dale-elk",
        "pass-v2-kinds-000002",
        NOW + 60,
    );
    assert_eq!(enter_v2(&f, &v2_again, Some(KEY), Some(&keys)).status, 200);
    // Neither: the address is an old Admin address, as before.
    let off = enter_v2(&f, &v2, None, None);
    assert_eq!(off.status, 302);
    assert_eq!(header(&off, "Location"), Some("/admin/studio/"));
}

#[test]
fn a_v2_pass_signed_by_anyone_else_gets_nothing() {
    let f = fixture("pass-v2-forged");
    let (_, set) = passes::test_key(7, "hq-1");
    let keys = public_keys_serving(set);
    // Someone else's private key, claiming the published key's name.
    let (other, _) = passes::test_key(8, "hq-1");
    let forged = passes::sign_v2(
        &other,
        "hq-1",
        "localhost",
        "intruder",
        "pass-v2-forged-00001",
        NOW + 60,
    );
    let resp = enter_v2(&f, &forged, None, Some(&keys));
    assert_eq!(resp.status, 403);
    assert!(header(&resp, "Set-Cookie").is_none());
    assert!(Users::load(&f.dir.join(".openblog/users.json"))
        .map(|users| users.find("intruder").is_none())
        .unwrap_or(true));
}
