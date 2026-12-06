use super::tv_remote::{Action, Peer, RemoteError, RemoteSessions};
use std::time::{Duration, Instant};

#[test]
fn browser_code_expires_and_is_redeemed_once() {
    let now = Instant::now();
    let mut remote = RemoteSessions::default();
    let expired = remote.new_code(now);
    assert_eq!(
        remote.redeem(&expired, None, now + Duration::from_secs(90)),
        Err(RemoteError::CodeExpired)
    );
    let valid = remote.new_code(now);
    let token = remote.redeem(&valid, None, now).unwrap();
    assert_ne!(token, valid);
    assert_eq!(
        remote.redeem(&valid, None, now),
        Err(RemoteError::CodeExpired)
    );
    assert_eq!(remote.check(&token, now), Ok(()));
}

#[test]
fn rotating_and_clearing_a_code_revoke_only_the_unused_code() {
    let now = Instant::now();
    let mut remote = RemoteSessions::default();
    let old_code = remote.new_code(now);
    let new_code = remote.new_code(now);
    assert_eq!(
        remote.redeem(&old_code, None, now),
        Err(RemoteError::CodeExpired)
    );
    remote.clear_code();
    assert_eq!(
        remote.redeem(&new_code, None, now),
        Err(RemoteError::CodeExpired)
    );

    let code = remote.new_code(now);
    let token = remote.redeem(&code, None, now).unwrap();
    remote.clear_code();
    assert_eq!(remote.check(&token, now), Ok(()));
}

#[test]
fn disconnected_and_idle_sessions_cannot_control_tv() {
    let now = Instant::now();
    let mut remote = RemoteSessions::default();
    let code = remote.new_code(now);
    let token = remote.redeem(&code, None, now).unwrap();
    remote.disconnect();
    assert_eq!(remote.check(&token, now), Err(RemoteError::Disconnected));
    let code = remote.new_code(now);
    let token = remote.redeem(&code, None, now).unwrap();
    assert_eq!(
        remote.check(&token, now + Duration::from_secs(45)),
        Err(RemoteError::Disconnected)
    );
}

#[test]
fn repeated_request_returns_the_original_result() {
    let now = Instant::now();
    let mut remote = RemoteSessions::default();
    let code = remote.new_code(now);
    let token = remote.redeem(&code, None, now).unwrap();
    let action = Action::Search {
        query: "火影忍者".into(),
    };
    let first = remote.submit(&token, 1, action.clone(), now).unwrap();
    let retry = remote.submit(&token, 1, action, now).unwrap();
    let pending = remote.take(now).unwrap();
    assert!(matches!(pending.action, Action::Search { .. }));
    assert!(remote.take(now).is_none());
    remote.finish(pending.ticket, "电视已接受搜索".into());
    assert_eq!(&*first.borrow(), &*retry.borrow());
    assert_eq!(first.borrow().as_deref(), Some("电视已接受搜索"));
}

#[test]
fn disconnect_cancels_queued_actions_and_late_receipts() {
    let now = Instant::now();
    let mut remote = RemoteSessions::default();
    let code = remote.new_code(now);
    let token = remote.redeem(&code, None, now).unwrap();
    let old = remote.submit(&token, 1, Action::Back, now).unwrap();
    let pending = remote.take(now).unwrap();
    remote.disconnect();
    assert!(remote.take(now).is_none());
    remote.finish(pending.ticket, "已返回".into());
    assert_ne!(old.borrow().as_deref(), Some("已返回"));
}

#[test]
fn browser_fill_requires_public_content_and_keeps_the_original_text() {
    use super::tv_remote::validate_action;
    let public = Action::Fill {
        field: "target-1".into(),
        value: "https://example.org/长地址?Name=%2F".into(),
        public: true,
    };
    assert_eq!(validate_action(&public, false), Ok(()));
    assert_eq!(
        validate_action(
            &Action::Fill {
                field: "query".into(),
                value: "火影忍者：疾风传".into(),
                public: true,
            },
            false,
        ),
        Ok(())
    );
    for action in [
        Action::Fill {
            field: "target-1".into(),
            value: "https://example.org/?token=private".into(),
            public: true,
        },
        Action::Fill {
            field: "target-1".into(),
            value: "https://example.org/公开".into(),
            public: false,
        },
        Action::Pause,
    ] {
        assert_eq!(
            validate_action(&action, false),
            Err(RemoteError::Unsupported)
        );
    }
}

#[test]
fn voice_actions_are_app_only_and_keep_omitted_playback_arguments() {
    use super::tv_remote::validate_action;
    use serde_json::{json, Value};

    for input in [
        json!({"kind":"resumeHistory"}),
        json!({"kind":"jumpEpisode","episode":8.0}),
        json!({"kind":"seekTo","seconds":0}),
        json!({"kind":"setRate","rate":1.5}),
        json!({"kind":"setSubtitle","mode":"zh"}),
        json!({"kind":"skipIntro"}),
        json!({"kind":"setAutoNext","enabled":false}),
        json!({"kind":"playbackStatus","query":"remaining"}),
        json!({"kind":"favorite"}),
        json!({"kind":"track"}),
    ] {
        let action: Action = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(validate_action(&action, true), Ok(()));
        assert_eq!(validate_action(&action, false), Err(RemoteError::Unsupported));
        let output: Value = serde_json::to_value(&action).unwrap();
        assert_eq!(output, input);
    }
    let unsupported = Action::SetRate { rate: 3.0, playback: None };
    assert_eq!(validate_action(&unsupported, true), Err(RemoteError::Invalid));
}

#[test]
fn takeover_consent_cannot_disconnect_a_later_session() {
    let now = Instant::now();
    let mut remote = RemoteSessions::default();
    let code = remote.new_code(now);
    let first = remote.redeem(&code, None, now).unwrap();
    let app = Peer::App {
        install: "phone".into(),
        name: "手机".into(),
    };
    let Err(RemoteError::Occupied(expected)) = remote.check_slot(&app, None, now) else {
        panic!("new connection must require confirmation");
    };
    assert_eq!(remote.check(&first, now), Ok(()));
    let next_code = remote.new_code(now);
    assert_eq!(
        remote.redeem("wrong", Some(expected), now),
        Err(RemoteError::CodeExpired)
    );
    let second = remote.redeem(&next_code, Some(expected), now).unwrap();
    let current = remote.connection(now).unwrap().id;
    assert_eq!(
        remote.check_slot(&app, Some(expected), now),
        Err(RemoteError::Occupied(current))
    );
    assert_eq!(remote.check(&second, now), Ok(()));
}
