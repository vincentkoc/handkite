use super::*;
use serde_json::{Value, json};
use std::io::Write;

const APP: &str = "org.example.Handkite.Sample";
const ID: &str = "00000000-1111-4222-8333-444444444444";

fn key() -> DeviceKey {
    DeviceKey::new("phone").unwrap()
}

fn sample() -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let encoder = png::Encoder::new(&mut bytes, 2, 2);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[4, 3, 2, 1]).unwrap();
    }
    bytes
}

fn outline() -> Value {
    json!({
        "mode":"outline","revision":ID,"elapsedMs":6,
        "context":{"bundle":APP,"foreground":true,"lock":"unknown","width":1,"height":1,"scale":2.0,"orientation":1},
        "nodes":[
            {"role":"application","identifier":"","label":"Sample","enabled":true,"selected":false,
             "frame":{"x":0,"y":0,"width":1,"height":1}},
            {"parent":0,"role":"button","identifier":"add","label":"a < b & \"quote\"","enabled":true,"selected":false},
            {"parent":0,"role":"secureTextField","identifier":"omit","label":"omit","enabled":true,"selected":false},
            {"parent":2,"role":"staticText","identifier":"","label":"omit","value":"omit","enabled":true,"selected":false}
        ]
    })
}

fn checked(body: Value, png: &[u8]) -> Result<(DeviceState, String), Fault> {
    serde_json::from_value::<model::Outline>(body)
        .map_err(|_| Fault::Protocol)?
        .validate(APP, Platform::Phone, Some((ImageFormat::Png, png)))
}

#[test]
fn paired_jpeg_and_png_cannot_substitute_for_each_other() {
    let mut packet = json!({"v":1,"id":2,"pngBytes":0,"jpegBytes":40,"observation":outline()});
    let jpeg = Read::Outline(ImageFormat::Jpeg);
    let png = Read::Outline(ImageFormat::Png);
    let reply: Reply = serde_json::from_value(packet.clone()).unwrap();
    assert!(reply.check(jpeg, 2, 40).is_ok());
    assert!(reply.check(png, 2, 40).is_err());
    assert!(reply.check(jpeg, 2, 39).is_err());
    packet.as_object_mut().unwrap().remove("jpegBytes");
    packet["pngBytes"] = json!(40);
    let reply: Reply = serde_json::from_value(packet).unwrap();
    assert!(reply.check(jpeg, 2, 40).is_err());
    assert!(reply.check(png, 2, 40).is_ok());
    assert!(
        reply
            .observation
            .unwrap()
            .validate(APP, Platform::Phone, Some((ImageFormat::Jpeg, &sample())))
            .is_err()
    );
}

#[test]
fn preview_requires_an_exclusive_bounded_jpeg_attachment() {
    let packet = json!({"v":1,"id":2,"pngBytes":0,"jpegBytes":7,
        "status":{"bundle":APP,"foreground":true,"lock":"unknown"}});
    let reply: Reply = serde_json::from_value(packet.clone()).unwrap();
    assert!(reply.check(Read::Preview(1), 2, 7).is_ok());
    assert!(reply.check(Read::Preview(3), 2, 7).is_err());
    assert!(reply.check(Read::Preview(1), 2, 6).is_err());
    assert!(reply.check(Read::Status, 2, 7).is_err());
    for (field, size) in [
        ("pngBytes", 7),
        ("jpegBytes", 0),
        ("jpegBytes", 1024 * 1024 + 1),
    ] {
        let mut malformed = packet.clone();
        malformed[field] = json!(size);
        let reply: Reply = serde_json::from_value(malformed).unwrap();
        assert!(reply.check(Read::Preview(1), 2, size).is_err());
    }
    assert!(model::check_preview(&sample(), 1).is_err());
    assert!(model::check_preview(&[0xff, 0xd8, 0xff, 0xd9], 1).is_err());
}

#[test]
fn tree_reads_require_the_requested_mode_and_forbid_attachments() {
    let mut body = outline();
    body["mode"] = json!("tree");
    let tree = |body| {
        serde_json::from_value::<model::Outline>(body)
            .unwrap()
            .validate(APP, Platform::Phone, None)
    };
    assert!(tree(body.clone()).is_ok());
    assert!(tree(outline()).is_err());
    assert!(checked(body.clone(), &sample()).is_err());
    assert!(checked(outline(), &[]).is_err());
    let reply: Reply =
        serde_json::from_value(json!({"v":1,"id":2,"pngBytes":1,"observation":body})).unwrap();
    assert!(reply.check(Read::Tree, 2, 1).is_err());
    body["nodes"][1]["parent"] = json!(9);
    assert!(tree(body).is_err());
}

#[test]
fn projection_keeps_the_tree_but_never_manufactures_authority() {
    let (state, xml) = checked(outline(), &sample()).unwrap();
    assert_eq!(state.lock, handkite_core::protocol::LockState::Uncertain);
    assert!(!state.wda_ready);
    assert_eq!(state.foreground_app.as_deref(), Some(APP));
    assert!(
        xml.contains(
            r#"XCUIElementTypeButton name="add" label="a &lt; b &amp; &quot;quote&quot;""#
        )
    );
    assert!(!xml.contains("omit"));
    assert!(!xml.contains("visible="));
    assert!(!xml.contains("hittable="));
    let mut numbered = outline();
    numbered["nodes"][1]["role"] = json!("element.1234");
    assert!(checked(numbered, &sample()).is_ok());
}

#[test]
fn outline_rejects_cross_app_evidence_out_of_order_nodes_and_mismatched_images() {
    let png = sample();
    for (path, bad) in [
        ("/context/bundle", json!("org.example.Other")),
        ("/context/lock", json!("unlocked")),
        ("/context/foreground", json!(false)),
        ("/context/scale", json!(3)),
        ("/context/orientation", json!(7)),
        ("/nodes/0/role", json!("window")),
        ("/nodes/0/frame/x", json!(1)),
        ("/nodes/1/role", json!("button/>")),
        ("/nodes/1/parent", json!(1)),
        ("/nodes/3/parent", json!(1)),
        ("/mode", json!("targets")),
        ("/elapsedMs", json!(5000)),
        ("/revision", json!("other")),
    ] {
        let mut data = outline();
        *data.pointer_mut(path).unwrap() = bad;
        assert!(checked(data, &png).is_err(), "{path}");
    }
    let mut invalid = outline();
    invalid["nodes"][1]["target"] = json!(ID);
    assert!(checked(invalid, &png).is_err());
    assert!(checked(outline(), &png[..png.len() - 1]).is_err());
    let mut trailing = png.clone();
    trailing.extend_from_slice(&png);
    assert!(checked(outline(), &trailing).is_err());
    let mut damaged = png;
    damaged[37] ^= 1;
    assert!(checked(outline(), &damaged).is_err());
}

#[test]
fn auth_response_pins_version_id_app_platform_actions_and_body() {
    let initial = json!({"v":1,"id":1,"pngBytes":0,"hello":{"session":ID,"bundle":APP,"platform":"iphone","actions":[],"maxAgeMs":5000}});
    let valid = |value: Value| {
        let reply: Reply = serde_json::from_value(value).unwrap();
        reply
            .check(Read::Hello, 1, 0)
            .and_then(|_| reply.hello.unwrap().check(APP, Platform::Phone))
    };
    assert!(valid(initial.clone()).is_ok());
    for (path, bad) in [
        ("/v", json!(2)),
        ("/id", json!(2)),
        ("/pngBytes", json!(1)),
        ("/hello/platform", json!("simulator")),
        ("/hello/bundle", json!("org.example.Other")),
        ("/hello/actions", json!(["tap"])),
        ("/hello/session", json!("fake")),
        ("/hello/maxAgeMs", json!(9999)),
    ] {
        let mut data = initial.clone();
        *data.pointer_mut(path).unwrap() = bad;
        assert_eq!(valid(data), Err(Fault::Protocol));
    }
    let mut data = initial;
    data["error"] = json!("wrongApp");
    assert_eq!(valid(data), Err(Fault::Protocol));
}

#[tokio::test]
async fn capability_and_device_refusals_write_nothing_to_the_test() {
    use tokio::io::{AsyncWriteExt, duplex};
    let (socket, mut peer) = duplex(128);
    peer.write_all(b"HKR1").await.unwrap();
    peer.write_all(&[3; 32]).await.unwrap();
    let channel = Channel::open(socket, &[2; 32]).await.unwrap();
    let mut client = Client {
        channel,
        device: key(),
        app: APP.into(),
        platform: Platform::Phone,
        failed: false,
        revision: Revision(0),
    };
    for input in [
        json!({"method":"status","device":"phone"}),
        json!({"method":"observe","device":"phone"}),
        json!({"method":"observe_image","device":"phone"}),
        json!({"method":"observe_outline","device":"phone"}),
        json!({"method":"acquire","owner":"reader","ttl_ms":5000}),
        json!({"method":"observe_targets","device":"phone"}),
        json!({"method":"observe_alert","device":"phone"}),
        json!({"method":"observe_navigation","device":"phone"}),
    ] {
        let reply = client.reply(serde_json::from_value(input).unwrap()).await;
        assert!(matches!(reply,wire::Reply::Error{code,..} if code=="NativeReadOnly"));
    }
    let reply = client
        .reply(Request::NativeRead {
            device: DeviceKey::new("other").unwrap(),
            kind: NativeRead::Status,
            format: None,
        })
        .await;
    assert!(matches!(reply,wire::Reply::Error{code,..} if code=="DeviceMismatch"));
    assert_eq!(client.revision, Revision(0));
    assert!(!client.closed());
    drop(client);
    let mut bytes = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut peer, &mut bytes)
        .await
        .unwrap();
    assert!(bytes.is_empty());
}

#[tokio::test(start_paused = true)]
async fn broken_greeting_or_record_closes_the_session_without_retries() {
    use tokio::io::{AsyncWriteExt, duplex};
    for bad in [
        vec![],
        vec![255; 4],
        vec![0, 0, 0, 20].into_iter().chain([0; 20]).collect(),
    ] {
        let (socket, mut peer) = duplex(128);
        peer.write_all(b"HKR1").await.unwrap();
        peer.write_all(&[7; 32]).await.unwrap();
        peer.write_all(&bad).await.unwrap();
        let mut channel = Channel::open(socket, &[3; 32]).await.unwrap();
        assert!(channel.exchange(Read::Hello).await.is_err());
        assert!(channel.is_closed());
        assert!(matches!(
            channel.exchange(Read::Hello).await,
            Err(Fault::Transport)
        ));
    }
}

/// The standalone iOS harness passes only a loopback port, a private socket
/// directory, and the one-run launch key via stdin. Never open USB in this test.
#[test]
#[ignore = "requires the standalone Handkite Runner simulator harness"]
fn standalone_simulator() {
    use std::io::Read as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::net::TcpStream;
    struct Local {
        runtime: Runtime,
        client: RefCell<Client<TcpStream>>,
    }
    impl Dispatcher for Local {
        fn dispatch(&self, request: Request) -> wire::Reply {
            self.runtime
                .block_on(self.client.borrow_mut().reply(request))
        }
    }
    let port: u16 = std::env::var("HANDKITE_SIMULATOR_PORT")
        .unwrap()
        .parse()
        .unwrap();
    assert!(port >= 1024);
    let dir = std::path::PathBuf::from(std::env::var_os("HANDKITE_SIMULATOR_RUNTIME").unwrap());
    let listener = crate::local_socket::bind_protected(&dir).unwrap();
    let mut secret = Zeroizing::new([0u8; 32]);
    std::io::stdin().read_exact(&mut *secret).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let client = runtime.block_on(async {
        let socket = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        socket.set_nodelay(true).unwrap();
        Client::open(socket, &secret, &key(), APP, Platform::Simulator)
            .await
            .unwrap()
    });
    drop(secret);
    let server = Local {
        runtime,
        client: RefCell::new(client),
    };
    let done = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&done);
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_exact(&mut [0u8; 1]);
        stop.store(true, Ordering::Release);
    });
    println!("HANDKITE_SIMULATOR_READY");
    std::io::stdout().flush().unwrap();
    let start = std::time::Instant::now();
    crate::local_socket::serve_until(listener, &server, || {
        done.load(Ordering::Acquire) || start.elapsed() > Duration::from_secs(80)
    })
    .unwrap();
    let mut client = server.client.into_inner();
    assert!(!client.closed() && client.revision.0 >= 2);
    server
        .runtime
        .block_on(client.channel.exchange(Read::Shutdown))
        .unwrap();
}
