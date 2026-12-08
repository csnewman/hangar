//! An environment that joins its owner's tailnet: its template says so,
//! with a login server or Tailscale's own, and its start waits at
//! Tailscale's login link, which its owner alone is shown, since whoever
//! follows it makes the environment their device.

use hangar_suite::worker::TAILSCALE_LOGIN;
use hangar_suite::{Server, body, eventually, frontendapi, machine, status};
use serde_json::json;

#[tokio::test]
async fn its_start_shows_the_owner_alone_where_to_sign_in() {
    let Some(s) = Server::start() else { return };
    let admin = s.admin().await;
    let _w = s.worker("w1");
    let bob = s.user(&admin, "bob").await;

    let mut t = machine("Corp", "shared");
    t["spec"]["tailscale"] = json!({ "login_server": "https://headscale.example.com/" });
    let t = admin
        .create_template(&body(t))
        .await
        .expect("the template")
        .into_inner();
    let spec = serde_json::to_value(&t.spec).unwrap();
    assert_eq!(
        spec["tailscale"],
        json!({ "login_server": "https://headscale.example.com" }),
        "kept without its trailing slash"
    );

    let e = bob
        .create_environment(&body(json!({ "template_id": t.id, "name": "corp-1" })))
        .await
        .expect("the environment")
        .into_inner();
    let link = format!("{TAILSCALE_LOGIN}{}", e.id);
    let seen = |c: frontendapi::Client| {
        let id = e.id.clone();
        async move {
            let e = c.get_environment(&id).await.ok()?.into_inner();
            let p = serde_json::to_value(e.progress?).ok()?;
            (p["step"] == json!("tailscale")).then_some(p)
        }
    };
    let mine = eventually("the owner's view of the start", || seen(bob.clone())).await;
    assert_eq!(mine["sign_in"], json!(link));

    let theirs = eventually("an admin's view of the start", || seen(admin.clone())).await;
    assert_eq!(
        theirs.get("sign_in"),
        None,
        "an administrator looking on is not given the link"
    );
}

#[tokio::test]
async fn a_login_server_is_a_url() {
    let Some(s) = Server::start() else { return };
    let admin = s.admin().await;
    let mut t = machine("Corp", "shared");
    t["spec"]["tailscale"] = json!({ "login_server": "headscale.example.com" });
    assert_eq!(status(admin.create_template(&body(t)).await), Some(400));

    let mut t = machine("Tailscale's own", "shared");
    t["spec"]["tailscale"] = json!({});
    let t = admin
        .create_template(&body(t))
        .await
        .expect("a template joining a tailnet at Tailscale's own server")
        .into_inner();
    assert_eq!(
        serde_json::to_value(&t.spec).unwrap()["tailscale"],
        json!({})
    );
}
