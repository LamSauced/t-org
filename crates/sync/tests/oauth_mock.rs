//! OAuth client + bearer-authenticated CalDAV against the Google mock.

#[allow(dead_code)]
#[path = "../src/mock_google.rs"]
mod mock_google;
#[allow(dead_code)]
#[path = "../src/radicale.rs"]
mod radicale;

use mock_google::{CLIENT_ID, CLIENT_SECRET, MockGoogle};
use radicale::Radicale;
use torg_sync::caldav::{Client, Credentials, Error as DavError};
use torg_sync::oauth::{Error, Pkce, Provider, random_state};

fn provider(m: &MockGoogle, secret: &str) -> Provider {
    Provider {
        auth_url: m.auth_url(),
        token_url: m.token_url(),
        client_id: CLIENT_ID.into(),
        client_secret: Some(secret.into()),
        scopes: torg_sync::oauth::google::SCOPES.into(),
        extra_params: torg_sync::oauth::google::extra_params(),
    }
}

#[tokio::test]
async fn code_exchange_refresh_and_revocation() {
    let Some(r) = Radicale::start_with_users(&[("lam@example.com", MockGoogle::RADICALE_PASSWORD)])
    else {
        return;
    };
    let m = MockGoogle::start(&r.url()).await;
    let p = provider(&m, CLIENT_SECRET);
    let redirect = "http://127.0.0.1:53682/callback";
    let pkce = Pkce::new();
    let state = random_state();
    let url = p.authorize_url(redirect, &state, &pkce).unwrap();
    let (got_redirect, code, got_state) = m.approve(&url, "lam@example.com");
    assert_eq!(
        (got_redirect.as_str(), got_state.as_str()),
        (redirect, state.as_str())
    );

    // A wrong PKCE verifier is rejected, and codes are single-use.
    assert!(matches!(
        p.exchange_code(&code, "wrong-verifier", redirect).await,
        Err(Error::InvalidGrant)
    ));
    let (_, code, _) = m.approve(&url, "lam@example.com");
    let tokens = p
        .exchange_code(&code, &pkce.verifier, redirect)
        .await
        .unwrap();
    assert_eq!(tokens.email.as_deref(), Some("lam@example.com"));
    assert!(tokens.refresh_token.is_some());
    assert!(!tokens.expires_within(60));
    assert!(matches!(
        p.exchange_code(&code, &pkce.verifier, redirect).await,
        Err(Error::InvalidGrant)
    ));
    assert!(
        !format!("{tokens:?}").contains(&tokens.access_token),
        "tokens must not appear in debug output"
    );

    // Bearer CalDAV access works with the token; discovery through the principal.
    let dav = Client::new(
        &format!("{}/lam@example.com/", m.base),
        Credentials::Bearer(tokens.access_token.clone()),
    )
    .unwrap();
    dav.discover().await.unwrap();
    dav.make_calendar(&format!("{}/lam@example.com/events/", m.base), "Primary")
        .await
        .unwrap();
    assert_eq!(dav.discover().await.unwrap().len(), 1);

    // Refresh keeps the refresh token (Google doesn't rotate it).
    let refreshed = p.refresh(&tokens).await.unwrap();
    assert_ne!(refreshed.access_token, tokens.access_token);
    assert_eq!(refreshed.refresh_token, tokens.refresh_token);
    assert_eq!(refreshed.email.as_deref(), Some("lam@example.com"));

    // Wrong client secret.
    assert!(matches!(
        provider(&m, "nope").refresh(&tokens).await,
        Err(Error::Server(_))
    ));

    // Revoked: refresh fails with InvalidGrant, CalDAV says 401.
    m.revoke_all();
    assert!(matches!(
        p.refresh(&refreshed).await,
        Err(Error::InvalidGrant)
    ));
    let dav = Client::new(
        &format!("{}/lam@example.com/", m.base),
        Credentials::Bearer(refreshed.access_token),
    )
    .unwrap();
    assert!(matches!(dav.discover().await, Err(DavError::Unauthorized)));
}
