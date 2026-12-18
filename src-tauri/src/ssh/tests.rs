use super::*;
use crate::storage::tests::TempDir;
use russh::{
    keys::{
        ssh_key::{private::Ed25519Keypair, Cipher, Kdf, LineEnding},
        PublicKey,
    },
    server::{self, Auth, Session},
    ChannelId, Pty,
};
use serde_json::Value;
use tokio::{net::TcpListener, task::JoinHandle};

const TAB: u32 = 1;
const GENERATION: u32 = 2;
const PASSWORD: &str = "local test password";
const KEY_PASSPHRASE: &str = "local key passphrase";
const MFA_SEED: &str = "otpauth://totp/fixture?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&period=300";

#[derive(Clone, Copy)]
enum MfaScenario {
    Normal,
    Renumbered,
    Ambiguous,
    UnknownCode,
    RepeatMenu,
    RepeatOtp,
    RejectOnce,
    RejectClosed,
    CancelBeforeCode,
}

struct TestServer {
    user_key: Option<PublicKey>,
    authenticated_key: bool,
    round: u8,
    mfa: bool,
    otp_value: Option<String>,
    mfa_scenario: MfaScenario,
}

fn fixture_key(seed: u8) -> PrivateKey {
    PrivateKey::new(Ed25519Keypair::from_seed(&[seed; 32]).into(), "sTerm test").unwrap()
}

impl server::Handler for TestServer {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        assert!(self.user_key.is_none());
        assert_eq!(user, "probe");
        Ok(if password == PASSWORD && self.mfa {
            Auth::Reject {
                proceed_with_methods: Some([MethodKind::KeyboardInteractive].as_slice().into()),
                partial_success: true,
            }
        } else if password == PASSWORD {
            Auth::Accept
        } else {
            Auth::Reject {
                proceed_with_methods: Some([MethodKind::Password].as_slice().into()),
                partial_success: false,
            }
        })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        assert_eq!(user, "probe");
        assert_eq!(
            Some(key.public_key.key_data()),
            self.user_key.as_ref().map(PublicKey::key_data)
        );
        self.authenticated_key = true;
        Ok(Auth::Reject {
            proceed_with_methods: Some([MethodKind::KeyboardInteractive].as_slice().into()),
            partial_success: true,
        })
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _: &str,
        _: &str,
        response: Option<server::Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        if self.mfa {
            let answers: Vec<_> = response.into_iter().flatten().collect();
            let menu = match self.mfa_scenario {
                MfaScenario::Renumbered => "\n2. OTP_RADIUS\n7. OTP\n9. SMS\nOption> ",
                MfaScenario::Ambiguous => "\n1. OTP\n2. OTP\n3. SMS\nOption> ",
                _ => "\n1. OTP\n2. OTP_RADIUS\n3. SMS\nOption> ",
            };
            let (instructions, field) = match self.round {
                0 => ("Please Select MFA Option", menu),
                1 => {
                    self.otp_value = Some(String::from_utf8(answers[0].as_ref().to_vec()).unwrap());
                    if matches!(self.mfa_scenario, MfaScenario::UnknownCode) {
                        ("Additional verification required", "Unknown verification: ")
                    } else if self.otp_value.as_deref() == Some("3") {
                        ("Please Enter MFA Code.", "[SMS Code]: ")
                    } else {
                        ("Please Enter MFA Code.", "[OTP Code]: ")
                    }
                }
                _ => {
                    assert!(!matches!(self.mfa_scenario, MfaScenario::CancelBeforeCode), "取消后不得提交 OTP");
                    let selection = if matches!(self.mfa_scenario, MfaScenario::Renumbered) { "7" } else { "1" };
                    assert_eq!(self.otp_value.as_deref(), Some(selection));
                    let received = std::str::from_utf8(answers[0].as_ref()).unwrap();
                    let seed = totp::Totp::parse(MFA_SEED).unwrap();
                    let seconds = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_secs();
                    assert!([seconds, seconds - 1].into_iter().any(|time| seed
                        .at(time)
                        .unwrap()
                        .value
                        == received));
                    match self.mfa_scenario {
                        MfaScenario::RepeatMenu => {
                            self.round = 1;
                            self.mfa_scenario = MfaScenario::Normal;
                            return Ok(Auth::Partial {
                                name: "MFA".into(), instructions: "Please Select MFA Option".into(),
                                prompts: vec![(menu.into(), true)].into(),
                            });
                        }
                        MfaScenario::RepeatOtp => {
                            self.mfa_scenario = MfaScenario::Normal;
                            return Ok(Auth::Partial {
                                name: "MFA".into(), instructions: "Please Enter MFA Code.".into(),
                                prompts: vec![("[OTP Code]: ".into(), false)].into(),
                            });
                        }
                        MfaScenario::RejectOnce | MfaScenario::RejectClosed => {
                            let methods = if matches!(self.mfa_scenario, MfaScenario::RejectOnce) {
                                vec![MethodKind::KeyboardInteractive]
                            } else { vec![] };
                            self.mfa_scenario = MfaScenario::Normal;
                            self.round = 0;
                            return Ok(Auth::Reject {
                                proceed_with_methods: Some(methods.as_slice().into()), partial_success: false,
                            });
                        }
                        _ => return Ok(Auth::Accept),
                    }
                }
            };
            self.round += 1;
            return Ok(Auth::Partial {
                name: "MFA".into(),
                instructions: instructions.into(),
                prompts: vec![(field.into(), true)].into(),
            });
        }
        assert!(self.authenticated_key);
        let answers: Vec<_> = response.into_iter().flatten().collect();
        let challenge = match self.round {
            0 => {
                assert!(answers.is_empty());
                vec![
                    ("Test password".into(), false),
                    ("Test device".into(), true),
                ]
            }
            1 => {
                assert_eq!(answers[0].as_ref(), b"local password");
                assert_eq!(answers[1].as_ref(), b"test device");
                vec![("Test OTP".into(), false)]
            }
            _ => {
                assert_eq!(answers[0].as_ref(), b"654321");
                return Ok(Auth::Accept);
            }
        };
        self.round += 1;
        Ok(Auth::Partial {
            name: "Local test authentication".into(),
            instructions: "Synthetic challenge".into(),
            prompts: challenge.into(),
        })
    }

    async fn channel_open_session(
        &mut self,
        _: russh::Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        cols: u32,
        rows: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        assert_eq!((term, cols, rows), ("xterm-256color", 80, 24));
        session.channel_success(channel)
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        session.data(channel, b"probe> ".as_slice())
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        cols: u32,
        rows: u32,
        _: u32,
        _: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, format!("size {cols}x{rows}\r\n").into_bytes())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, data.to_vec())?;
        session.exit_status_request(channel, 0)?;
        session.close(channel)
    }
}

async fn next_event(events: &mut mpsc::UnboundedReceiver<Value>) -> Value {
    timeout(Duration::from_secs(5), events.recv())
        .await
        .unwrap()
        .unwrap()
}

fn check_output(event: Value, data: &[u8]) {
    assert_eq!(event["type"], "output");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(event["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, data);
}

type TestConnection = JoinHandle<Result<(), russh::Error>>;

async fn start_server(user_key: Option<PublicKey>) -> (u16, String, TestConnection) {
    let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
    let port = listener.local_addr().unwrap().port();
    let host_key = fixture_key(12);
    let fingerprint = host_key
        .public_key()
        .fingerprint(HashAlg::Sha256)
        .to_string();
    (
        port,
        fingerprint,
        start_connection(listener, host_key, user_key),
    )
}

fn start_connection(
    listener: Arc<TcpListener>,
    host_key: PrivateKey,
    user_key: Option<PublicKey>,
) -> TestConnection {
    start_fixture(listener, host_key, user_key, false)
}

fn start_fixture(
    listener: Arc<TcpListener>,
    host_key: PrivateKey,
    user_key: Option<PublicKey>,
    mfa: bool,
) -> TestConnection {
    start_fixture_scenario(listener, host_key, user_key, mfa, MfaScenario::Normal)
}

fn start_fixture_scenario(
    listener: Arc<TcpListener>,
    host_key: PrivateKey,
    user_key: Option<PublicKey>,
    mfa: bool,
    mfa_scenario: MfaScenario,
) -> TestConnection {
    let methods = if user_key.is_some() {
        MethodKind::PublicKey
    } else {
        MethodKind::Password
    };
    let config = Arc::new(server::Config {
        keys: vec![host_key],
        methods: [methods].as_slice().into(),
        auth_rejection_time: Duration::ZERO,
        ..Default::default()
    });
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        server::run_stream(
            config,
            socket,
            TestServer {
                user_key,
                authenticated_key: false,
                round: 0,
                mfa,
                otp_value: None,
                mfa_scenario,
            },
        )
        .await
        .unwrap()
        .await
    })
}

fn connect(
    state: &State,
    port: u16,
    host_keys: &Path,
    identity_file: Option<PathBuf>,
) -> mpsc::UnboundedReceiver<Value> {
    connect_with_profile(state, port, host_keys, identity_file, None)
}

fn connect_with_profile(
    state: &State,
    port: u16,
    host_keys: &Path,
    identity_file: Option<PathBuf>,
    profile: Option<profiles::ProfileStore>,
) -> mpsc::UnboundedReceiver<Value> {
    connect_with_automation(state, port, host_keys, identity_file, profile, false)
}

fn connect_with_automation(
    state: &State,
    port: u16,
    host_keys: &Path,
    identity_file: Option<PathBuf>,
    profile: Option<profiles::ProfileStore>,
    auto_otp: bool,
) -> mpsc::UnboundedReceiver<Value> {
    connect_observing(state, port, host_keys, identity_file, profile, auto_otp, |_| {})
}

fn connect_observing(
    state: &State,
    port: u16,
    host_keys: &Path,
    identity_file: Option<PathBuf>,
    profile: Option<profiles::ProfileStore>,
    auto_otp: bool,
    observe: impl Fn(&Value) + Send + Sync + 'static,
) -> mpsc::UnboundedReceiver<Value> {
    let (tx, events) = mpsc::unbounded_channel();
    let channel = Channel::new(move |body| {
        let event = body.deserialize().unwrap();
        observe(&event);
        let _ = tx.send(event);
        Ok(())
    });
    let options = Options {
        host: "127.0.0.1".into(),
        port,
        username: "probe".into(),
        identity_file,
    };
    state
        .connect(
            TAB,
            GENERATION,
            options,
            Size { cols: 80, rows: 24 },
            SessionFiles {
                hosts: host_keys.to_owned(),
                profile,
                auto_otp,
            },
            channel,
        )
        .unwrap();
    events
}

#[path = "automation_tests.rs"]
mod automation_tests;

fn respond(state: &State, event: &Value, answers: Vec<String>) {
    state
        .respond(
            TAB,
            GENERATION,
            event["request"].as_str().unwrap(),
            answers,
            false,
        )
        .unwrap();
}

async fn check_disconnected(server: JoinHandle<Result<(), russh::Error>>) {
    let _ = timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
}

async fn run_fixture(dir: &Path, identity: Option<PrivateKey>) {
    let user_key = identity.as_ref().map(|key| key.public_key().clone());
    let (port, fingerprint, server) = start_server(user_key).await;
    let host_keys = dir.join("host-keys.json");
    let host = format!("[127.0.0.1]:{port}");
    let uses_key = identity.is_some();
    let identity_file = identity.map(|key| {
        let file = dir.join("test-key");
        let encrypted = key
            .encrypt_with(
                Cipher::Aes256Ctr,
                Kdf::Bcrypt {
                    salt: vec![23; 16],
                    rounds: 4,
                },
                35,
                KEY_PASSPHRASE,
            )
            .unwrap();
        encrypted.write_openssh_file(&file, LineEnding::LF).unwrap();
        file
    });
    let state = State::default();
    let mut events = connect(&state, port, &host_keys, identity_file);
    assert!(state.has_generation(TAB,GENERATION));
    assert!(!state.has_generation(TAB,GENERATION+1));
    assert!(state.write(TAB,GENERATION,"before login").is_err());

    let event = next_event(&mut events).await;
    assert_eq!(event["prompt"]["type"], "hostKey");
    assert_eq!(event["prompt"]["fingerprint"], fingerprint);
    assert!(event["prompt"].get("previousFingerprint").is_none());
    assert!(state
        .send(
            TAB,
            GENERATION,
            TerminalAction::Input("input before login".into())
        )
        .is_err());
    let request = event["request"].as_str().unwrap();
    assert!(state
        .respond(TAB, GENERATION, "invalid", Vec::new(), false)
        .is_err());
    assert!(state
        .respond(TAB, GENERATION, request, vec!["extra".into()], false)
        .is_err());
    assert!(state
        .respond(TAB, GENERATION, request, Vec::new(), true)
        .is_err());
    respond(&state, &event, Vec::new());

    if uses_key {
        let event = next_event(&mut events).await;
        assert_eq!(event["prompt"]["fields"][0]["label"], "私钥口令");
        assert_eq!(event["prompt"]["fields"][0]["echo"], false);
        respond(&state, &event, vec![KEY_PASSPHRASE.into()]);
    }

    let event = next_event(&mut events).await;
    if uses_key {
        assert_eq!(event["prompt"]["type"], "credentials");
        assert_eq!(event["prompt"]["fields"][0]["echo"], false);
        assert_eq!(event["prompt"]["fields"][1]["echo"], true);
        assert!(state
            .respond(
                TAB,
                GENERATION,
                event["request"].as_str().unwrap(),
                vec!["local password".into(), "test device".into()],
                true
            )
            .is_err());
        respond(
            &state,
            &event,
            vec!["local password".into(), "test device".into()],
        );
        let event = next_event(&mut events).await;
        assert_eq!(event["prompt"]["fields"][0]["label"], "Test OTP");
        assert_eq!(event["prompt"]["fields"][0]["echo"], false);
        respond(&state, &event, vec!["654321".into()]);
    } else {
        assert_eq!(event["prompt"]["type"], "password");
        assert_eq!(event["prompt"]["canRemember"], false);
        respond(&state, &event, vec![PASSWORD.into()]);
    }

    assert_eq!(next_event(&mut events).await["type"], "connected");
    check_output(next_event(&mut events).await, b"probe> ");
    assert!(state.write(TAB,GENERATION+1,"stale input").is_err());
    assert!(!state.report_agent_event(TAB,GENERATION,"codex",crate::agent_turn::AgentEvent::Prompt));
    assert!(state.report_agent_event(TAB,GENERATION,"codex",crate::agent_turn::AgentEvent::Complete));
    assert!(!state.report_agent_event(TAB,GENERATION,"codex",crate::agent_turn::AgentEvent::Complete));
    state
        .send(
            TAB,
            GENERATION,
            TerminalAction::Resize(Size {
                cols: 112,
                rows: 33,
            }),
        )
        .unwrap();
    check_output(next_event(&mut events).await, b"size 112x33\r\n");
    state
        .send(TAB, GENERATION, TerminalAction::Input("回环终端\r".into()))
        .unwrap();
    check_output(next_event(&mut events).await, "回环终端\r".as_bytes());
    let event = next_event(&mut events).await;
    assert_eq!(event["type"], "closed");
    assert!(event["error"].is_null());
    check_disconnected(server).await;

    let saved: HostKeys = crate::storage::read_json(&host_keys).unwrap().unwrap();
    assert_eq!(saved.get(&host), Some(&fingerprint));
}

#[tokio::test]
async fn ssh_password_and_terminal_round_trip() {
    run_fixture(TempDir::new().path(), None).await;
}

#[tokio::test]
async fn mfa_menu_binds_totp_only_to_the_selected_otp_prompt() {
    let dir = TempDir::new();
    let config = dir.path().join("ssh-connections.json");
    let host_keys = dir.path().join("host-keys.json");
    let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
    let port = listener.local_addr().unwrap().port();
    let options = Options {
        host: "127.0.0.1".into(),
        port,
        username: "probe".into(),
        identity_file: None,
    };
    let rows = profiles::save(&config, None, "MFA fixture".into(), options).unwrap();
    let id = rows[0].id.clone();

    for (selection, saved) in [("1", false), ("1", true), ("2", true), ("3", true)] {
        let server = start_fixture(listener.clone(), fixture_key(12), None, true);
        let state = State::default();
        let profile = profiles::ProfileStore::new(config.clone(), id.clone());
        let mut events = connect_with_profile(&state, port, &host_keys, None, Some(profile));
        if !saved {
            let prompt = next_event(&mut events).await;
            assert_eq!(prompt["prompt"]["type"], "hostKey");
            respond(&state, &prompt, Vec::new());
        }
        let password = next_event(&mut events).await;
        assert_eq!(password["prompt"]["type"], "password");
        respond(&state, &password, vec![PASSWORD.into()]);
        let menu = next_event(&mut events).await;
        assert_eq!(menu["prompt"]["type"], "choice");
        assert_eq!(menu["prompt"]["choices"][1]["value"], "2");
        let access = state.prompts(TAB, GENERATION).unwrap();
        let menu_request = menu["request"].as_str().unwrap();
        assert!(access.totp_code(menu_request, Some(MFA_SEED)).is_err());
        assert!(access
            .respond(menu_request, vec!["4".into()], false)
            .is_err());
        respond(&state, &menu, vec![selection.into()]);
        let prompt = next_event(&mut events).await;
        let request = prompt["request"].as_str().unwrap();
        match selection {
            "1" => {
                assert_eq!(prompt["prompt"]["type"], "otp");
                assert_eq!(prompt["prompt"]["canImport"], true);
                assert_eq!(prompt["prompt"]["hasTotp"], saved);
                assert_eq!(access.totp_code(request, None).unwrap().is_some(), saved);
                let code = access
                    .totp_code(request, (!saved).then_some(MFA_SEED))
                    .unwrap()
                    .unwrap();
                assert!(events.try_recv().is_err());
                respond(&state, &prompt, vec![code.value]);
                assert_eq!(next_event(&mut events).await["type"], "connected");
                check_output(next_event(&mut events).await, b"probe> ");
                assert!(access.totp_code(request, None).is_err());
            }
            "2" => {
                assert_eq!(prompt["prompt"]["type"], "otp");
                assert_eq!(prompt["prompt"]["canImport"], false);
                assert!(access.totp_code(request, None).is_err());
            }
            _ => {
                assert_eq!(prompt["prompt"]["type"], "credentials");
                assert!(access.totp_code(request, None).is_err());
            }
        }
        state.close(TAB, GENERATION);
        assert_eq!(next_event(&mut events).await["type"], "closed");
        check_disconnected(server).await;
    }
}

#[tokio::test]
async fn saved_password_is_reused_and_rejected_password_can_be_replaced() {
    let dir = TempDir::new();
    let config = dir.path().join("ssh-connections.json");
    let host_keys = dir.path().join("host-keys.json");
    let listener = Arc::new(TcpListener::bind("127.0.0.1:0").await.unwrap());
    let port = listener.local_addr().unwrap().port();
    let host_key = fixture_key(12);
    let fingerprint = host_key
        .public_key()
        .fingerprint(HashAlg::Sha256)
        .to_string();
    let options = Options {
        host: "127.0.0.1".into(),
        port,
        username: "probe".into(),
        identity_file: None,
    };
    let rows = profiles::save(&config, None, "回环连接".into(), options.clone()).unwrap();
    let id = rows[0].id.clone();
    let store = || profiles::ProfileStore::new(config.clone(), id.clone());

    for attempt in ["first", "automatic", "rejected", "changed"] {
        let key = if attempt == "changed" {
            fixture_key(21)
        } else {
            host_key.clone()
        };
        if attempt == "rejected" {
            store()
                .password(options.clone(), fingerprint.clone())
                .unwrap()
                .unwrap()
                .remember("expired".into())
                .unwrap();
        }
        let server = start_connection(listener.clone(), key, None);
        let state = State::default();
        let mut events = connect_with_profile(&state, port, &host_keys, None, Some(store()));
        if attempt == "first" || attempt == "changed" {
            let event = next_event(&mut events).await;
            assert_eq!(event["prompt"]["type"], "hostKey");
            if attempt == "changed" {
                assert_eq!(event["prompt"]["previousFingerprint"], fingerprint);
            }
            respond(&state, &event, Vec::new());
        }
        if attempt != "automatic" {
            let event = next_event(&mut events).await;
            assert_eq!(
                event["prompt"]["type"], "password",
                "attempt {attempt}: {event}"
            );
            assert_eq!(event["prompt"]["canRemember"], true);
            assert_eq!(
                event["prompt"]["instructions"]
                    .as_str()
                    .unwrap()
                    .contains("未通过认证"),
                attempt == "rejected"
            );
            state
                .respond(
                    TAB,
                    GENERATION,
                    event["request"].as_str().unwrap(),
                    vec![PASSWORD.into()],
                    true,
                )
                .unwrap();
        }
        assert_eq!(next_event(&mut events).await["type"], "connected");
        check_output(next_event(&mut events).await, b"probe> ");
        state.close(TAB, GENERATION);
        assert_eq!(next_event(&mut events).await["type"], "closed");
        check_disconnected(server).await;
    }
}

#[tokio::test]
async fn ssh_encrypted_key_followed_by_multiple_interactive_rounds() {
    run_fixture(TempDir::new().path(), Some(fixture_key(34))).await;
}

#[tokio::test]
async fn changed_host_key_requires_confirmation_before_authentication() {
    for confirm in [false, true] {
        let dir = TempDir::new();
        let host_keys = dir.path().join("host-keys.json");
        let (port, fingerprint, server) = start_server(None).await;
        let host = format!("[127.0.0.1]:{port}");
        let previous = "SHA256:previous".to_owned();
        let saved = HostKeys::from([(host.clone(), previous.clone())]);
        std::fs::write(&host_keys, serde_json::to_vec(&saved).unwrap()).unwrap();
        let state = State::default();
        let mut events = connect(&state, port, &host_keys, None);

        let event = next_event(&mut events).await;
        assert_eq!(event["prompt"]["type"], "hostKey");
        assert_eq!(event["prompt"]["previousFingerprint"], previous);
        assert_eq!(event["prompt"]["fingerprint"], fingerprint);
        let saved: HostKeys = crate::storage::read_json(&host_keys).unwrap().unwrap();
        assert_eq!(saved.get(&host), Some(&previous));
        if confirm {
            respond(&state, &event, Vec::new());
            let event = next_event(&mut events).await;
            assert_eq!(event["prompt"]["type"], "password");
        }
        state.close(TAB, GENERATION);
        assert_eq!(next_event(&mut events).await["type"], "closed");
        check_disconnected(server).await;

        let saved: HostKeys = crate::storage::read_json(&host_keys).unwrap().unwrap();
        assert_eq!(
            saved.get(&host),
            Some(if confirm { &fingerprint } else { &previous })
        );
    }
}

#[tokio::test]
async fn confirmed_host_key_update_preserves_newer_trust_record() {
    let dir = TempDir::new();
    let host_keys = dir.path().join("host-keys.json");
    let (port, _, server) = start_server(None).await;
    let host = format!("[127.0.0.1]:{port}");
    let mut saved = HostKeys::from([(host.clone(), "SHA256:previous".to_owned())]);
    std::fs::write(&host_keys, serde_json::to_vec(&saved).unwrap()).unwrap();
    let state = State::default();
    let mut events = connect(&state, port, &host_keys, None);
    let prompt = next_event(&mut events).await;
    assert_eq!(prompt["prompt"]["previousFingerprint"], "SHA256:previous");

    saved.insert(host, "SHA256:newer".into());
    {
        let _lock = crate::storage::lock(&host_keys).unwrap();
        crate::storage::write(&host_keys, &serde_json::to_vec(&saved).unwrap(), false).unwrap();
    }
    respond(&state, &prompt, Vec::new());
    let event = next_event(&mut events).await;
    assert_eq!(event["type"], "closed");
    assert!(event["error"]
        .as_str()
        .unwrap()
        .contains("已被其他连接更新"));
    check_disconnected(server).await;
    assert_eq!(crate::storage::read_json(&host_keys).unwrap(), Some(saved));
}

#[tokio::test]
async fn closing_during_host_key_confirmation_disconnects() {
    let dir = TempDir::new();
    let host_keys = dir.path().join("host-keys.json");
    let (port, _, server) = start_server(None).await;
    let state = State::default();
    let mut events = connect(&state, port, &host_keys, None);
    let prompt = next_event(&mut events).await;
    assert_eq!(prompt["prompt"]["type"], "hostKey");

    state.close(TAB, GENERATION);
    assert!(state
        .respond(
            TAB,
            GENERATION,
            prompt["request"].as_str().unwrap(),
            Vec::new(),
            false,
        )
        .is_err());
    let event = next_event(&mut events).await;
    assert_eq!(event["type"], "closed");
    assert!(event["error"].is_null());
    check_disconnected(server).await;
    assert!(!host_keys.exists());
}

#[tokio::test]
async fn closing_connected_tab_disconnects() {
    let dir = TempDir::new();
    let host_keys = dir.path().join("host-keys.json");
    let (port, fingerprint, server) = start_server(None).await;
    let host = format!("[127.0.0.1]:{port}");
    let saved = HostKeys::from([(host, fingerprint)]);
    std::fs::write(&host_keys, serde_json::to_vec(&saved).unwrap()).unwrap();
    let state = State::default();
    let mut events = connect(&state, port, &host_keys, None);
    let prompt = next_event(&mut events).await;
    assert_eq!(prompt["prompt"]["type"], "password");
    respond(&state, &prompt, vec![PASSWORD.into()]);
    assert_eq!(next_event(&mut events).await["type"], "connected");
    check_output(next_event(&mut events).await, b"probe> ");

    state.close(TAB, GENERATION);
    let event = next_event(&mut events).await;
    assert_eq!(event["type"], "closed");
    assert!(event["error"].is_null());
    check_disconnected(server).await;
}
