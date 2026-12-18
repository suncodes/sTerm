use super::*;
use crate::storage;

struct Fixture {
    _dir: TempDir,
    config: PathBuf,
    hosts: PathBuf,
    listener: Arc<TcpListener>,
    options: Options,
    fingerprint: String,
    id: String,
}

impl Fixture {
    async fn new(seed: Option<&str>) -> Self {
        let dir = TempDir::new();
        let config = dir.path().join("ssh-connections.json");
        let hosts = dir.path().join("hosts.json");
        let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let port = listener.local_addr().unwrap().port();
        let fingerprint = fixture_key(12).public_key().fingerprint(HashAlg::Sha256).to_string();
        let options = Options { host: "127.0.0.1".into(), port, username: "probe".into(), identity_file: None };
        let rows = profiles::save(&config, None, "OTP automation fixture".into(), options.clone()).unwrap();
        let fixture = Self { _dir: dir, config, hosts, listener, options, fingerprint, id: rows[0].id.clone() };
        fixture.store().password(fixture.options.clone(), fixture.fingerprint.clone()).unwrap().unwrap()
            .remember(PASSWORD.into()).unwrap();
        if let Some(seed) = seed {
            fixture.store().totp(fixture.options.clone(), fixture.fingerprint.clone()).unwrap().unwrap()
                .remember(seed).unwrap();
        }
        let hosts = HostKeys::from([(format!("[127.0.0.1]:{port}"), fixture.fingerprint.clone())]);
        storage::write(&fixture.hosts, &serde_json::to_vec(&hosts).unwrap(), false).unwrap();
        fixture
    }

    fn store(&self) -> profiles::ProfileStore {
        profiles::ProfileStore::new(self.config.clone(), self.id.clone())
    }

    fn server(&self, scenario: MfaScenario) -> TestConnection {
        start_fixture_scenario(self.listener.clone(), fixture_key(12), None, true, scenario)
    }

    fn connect(&self, state: &State, enabled: bool) -> mpsc::UnboundedReceiver<Value> {
        connect_with_automation(state, self.options.port, &self.hosts, None, Some(self.store()), enabled)
    }

    async fn finish(&self, state: &State, events: &mut mpsc::UnboundedReceiver<Value>, server: TestConnection) {
        state.close(TAB, GENERATION);
        assert_eq!(next_event(events).await["type"], "closed");
        check_disconnected(server).await;
    }
}

#[tokio::test]
async fn enabled_otp_automation_connects_without_prompts_and_uses_the_actual_menu_value() {
    let fixture = Fixture::new(Some(MFA_SEED)).await;
    let server = fixture.server(MfaScenario::Renumbered);
    let state = State::default();
    let mut events = fixture.connect(&state, true);
    for kind in ["progress", "progress", "connected"] {
        let event = next_event(&mut events).await;
        assert_eq!(event["type"], kind);
        let raw = event.to_string();
        assert!(!raw.contains(MFA_SEED) && !raw.contains(PASSWORD));
    }
    check_output(next_event(&mut events).await, b"probe> ");
    fixture.finish(&state, &mut events, server).await;
}

#[tokio::test]
async fn disabled_automation_preserves_both_manual_steps_with_saved_totp() {
    let fixture = Fixture::new(Some(MFA_SEED)).await;
    let server = fixture.server(MfaScenario::Normal);
    let state = State::default();
    let mut events = fixture.connect(&state, false);
    let menu = next_event(&mut events).await;
    assert_eq!(menu["prompt"]["type"], "choice");
    assert!(events.try_recv().is_err());
    respond(&state, &menu, vec!["1".into()]);
    let otp = next_event(&mut events).await;
    assert_eq!(otp["prompt"]["type"], "otp");
    assert_eq!(otp["prompt"]["hasTotp"], true);
    let code = state.prompts(TAB, GENERATION).unwrap()
        .totp_code(otp["request"].as_str().unwrap(), None).unwrap().unwrap();
    assert!(events.try_recv().is_err());
    respond(&state, &otp, vec![code.value]);
    assert_eq!(next_event(&mut events).await["type"], "connected");
    check_output(next_event(&mut events).await, b"probe> ");
    fixture.finish(&state, &mut events, server).await;
}

#[tokio::test]
async fn unavailable_totp_and_ambiguous_menus_stay_manual() {
    for reason in ["missing", "changed-host", "corrupt", "ambiguous"] {
        let fixture = Fixture::new((reason != "missing").then_some(MFA_SEED)).await;
        if reason == "changed-host" {
            fixture.store().totp(fixture.options.clone(), "SHA256:other".into()).unwrap().unwrap()
                .remember(MFA_SEED).unwrap();
        } else if reason == "corrupt" {
            let mut config: Value = storage::read_json(&fixture.config).unwrap().unwrap();
            config[0]["protected_totp"] = Value::String("invalid credential".into());
            storage::write(&fixture.config, &serde_json::to_vec(&config).unwrap(), false).unwrap();
        }
        let scenario = if reason == "ambiguous" { MfaScenario::Ambiguous } else { MfaScenario::Normal };
        let server = fixture.server(scenario);
        let state = State::default();
        let mut events = fixture.connect(&state, true);
        assert_eq!(next_event(&mut events).await["type"], "notice", "{reason}");
        let menu = next_event(&mut events).await;
        assert_eq!(menu["prompt"]["type"], "choice", "{reason}");
        assert!(events.try_recv().is_err());
        fixture.finish(&state, &mut events, server).await;
    }
}

#[tokio::test]
async fn repeated_challenges_and_rejected_codes_continue_manually_without_automatic_retries() {
    for scenario in [MfaScenario::RepeatMenu, MfaScenario::RepeatOtp, MfaScenario::RejectOnce] {
        let fixture = Fixture::new(Some(MFA_SEED)).await;
        let server = fixture.server(scenario);
        let state = State::default();
        let mut events = fixture.connect(&state, true);
        assert_eq!(next_event(&mut events).await["type"], "progress");
        assert_eq!(next_event(&mut events).await["type"], "progress");
        assert_eq!(next_event(&mut events).await["type"], "notice");
        let mut prompt = next_event(&mut events).await;
        if prompt["prompt"]["type"] == "choice" {
            assert!(events.try_recv().is_err());
            respond(&state, &prompt, vec!["1".into()]);
            prompt = next_event(&mut events).await;
        }
        assert_eq!(prompt["prompt"]["type"], "otp");
        assert!(events.try_recv().is_err());
        let code = state.prompts(TAB, GENERATION).unwrap()
            .totp_code(prompt["request"].as_str().unwrap(), None).unwrap().unwrap();
        respond(&state, &prompt, vec![code.value]);
        assert_eq!(next_event(&mut events).await["type"], "connected");
        check_output(next_event(&mut events).await, b"probe> ");
        fixture.finish(&state, &mut events, server).await;
    }
}

#[tokio::test]
async fn server_refusing_further_authentication_surfaces_failure() {
    let fixture = Fixture::new(Some(MFA_SEED)).await;
    let server = fixture.server(MfaScenario::RejectClosed);
    let state = State::default();
    let mut events = fixture.connect(&state, true);
    for kind in ["progress", "progress", "notice"] {
        assert_eq!(next_event(&mut events).await["type"], kind);
    }
    let closed = next_event(&mut events).await;
    assert_eq!(closed["type"], "closed");
    assert!(closed["error"].as_str().unwrap().contains("认证失败"));
    check_disconnected(server).await;
}

#[tokio::test]
async fn unexpected_challenge_after_selection_is_manual_and_never_gets_a_totp() {
    let fixture = Fixture::new(Some(MFA_SEED)).await;
    let server = fixture.server(MfaScenario::UnknownCode);
    let state = State::default();
    let mut events = fixture.connect(&state, true);
    assert_eq!(next_event(&mut events).await["type"], "progress");
    assert_eq!(next_event(&mut events).await["type"], "notice");
    let prompt = next_event(&mut events).await;
    assert_eq!(prompt["prompt"]["type"], "credentials");
    assert!(state.prompts(TAB, GENERATION).unwrap()
        .totp_code(prompt["request"].as_str().unwrap(), None).is_err());
    fixture.finish(&state, &mut events, server).await;
}

#[tokio::test]
async fn closing_during_automatic_otp_prevents_submission_and_late_responses() {
    let fixture = Fixture::new(Some(MFA_SEED)).await;
    let server = fixture.server(MfaScenario::CancelBeforeCode);
    let state = State::default();
    let cancel_state = State(state.0.clone());
    let mut events = connect_observing(&state, fixture.options.port, &fixture.hosts, None, Some(fixture.store()), true, move |event| {
        if event["type"] == "progress" && event["message"].as_str().unwrap().contains("生成") {
            cancel_state.close(TAB, GENERATION);
        }
    });
    for kind in ["progress", "progress", "closed"] {
        assert_eq!(next_event(&mut events).await["type"], kind);
    }
    assert!(!state.has_generation(TAB, GENERATION));
    assert!(state.respond(TAB, GENERATION, "late-request", vec!["123456".into()], false).is_err());
    check_disconnected(server).await;
}

#[tokio::test]
async fn clearing_totp_after_automatic_selection_prevents_automatic_submission() {
    let fixture = Fixture::new(Some(MFA_SEED)).await;
    let server = fixture.server(MfaScenario::Normal);
    let state = State::default();
    let config_path = fixture.config.clone();
    let mut events = connect_observing(&state, fixture.options.port, &fixture.hosts, None, Some(fixture.store()), true, move |event| {
        if event["type"] == "progress" && event["message"].as_str().unwrap().contains("已选择") {
            let _lock = storage::lock(&config_path).unwrap();
            let mut config: Value = storage::read_json(&config_path).unwrap().unwrap();
            config[0]["protected_totp"] = Value::Null;
            config[0]["totp_revision"] = Value::String(uuid::Uuid::new_v4().to_string());
            storage::write(&config_path, &serde_json::to_vec(&config).unwrap(), false).unwrap();
        }
    });
    for kind in ["progress", "progress", "notice"] {
        assert_eq!(next_event(&mut events).await["type"], kind);
    }
    let prompt = next_event(&mut events).await;
    assert_eq!(prompt["prompt"]["type"], "otp");
    assert_eq!(prompt["prompt"]["hasTotp"], false);
    assert!(events.try_recv().is_err());
    fixture.finish(&state, &mut events, server).await;
}

#[tokio::test]
async fn short_lived_codes_return_to_manual_after_a_bounded_wait() {
    let seed = MFA_SEED.replace("period=300", "period=1");
    let fixture = Fixture::new(Some(&seed)).await;
    let server = fixture.server(MfaScenario::Normal);
    let state = State::default();
    let mut events = fixture.connect(&state, true);
    for kind in ["progress", "progress", "notice"] {
        let event = timeout(Duration::from_secs(4), next_event(&mut events)).await.unwrap();
        assert_eq!(event["type"], kind);
    }
    let prompt = next_event(&mut events).await;
    assert_eq!(prompt["prompt"]["type"], "otp");
    assert!(events.try_recv().is_err());
    fixture.finish(&state, &mut events, server).await;
}

#[tokio::test]
async fn automated_totp_requires_the_same_profile_account_and_verified_host() {
    let fixture = Fixture::new(Some(MFA_SEED)).await;
    for field in ["none", "id", "host", "port", "user", "fingerprint", "matching"] {
        let store = if field == "id" {
            profiles::ProfileStore::new(fixture.config.clone(), "another-profile".into())
        } else { fixture.store() };
        let fingerprint = if field == "fingerprint" { "SHA256:other".into() } else { fixture.fingerprint.clone() };
        let profile = (store, fingerprint);
        let mut options = fixture.options.clone();
        match field {
            "host" => options.host = "another-host".into(),
            "port" => options.port += 1,
            "user" => options.username = "another-user".into(),
            _ => {}
        }
        let code = automation::saved_code((field != "none").then_some(&profile), &options).await.unwrap();
        assert_eq!(code.is_some(), field == "matching", "{field}");
    }
}
