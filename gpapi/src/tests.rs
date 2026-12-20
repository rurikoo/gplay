use std::collections::HashMap;
use std::env;
use std::error::Error as StdError;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use googleplay_protobuf::{
    AcceptTosResponse, AndroidAppDeliveryData, AndroidCheckinRequest, AndroidCheckinResponse,
    AppFileMetadata, BulkDetailsEntry, BulkDetailsRequest, BulkDetailsResponse, BuyResponse,
    DeliveryResponse, DetailsResponse, DexMetadata, HttpCookie, Payload, ResponseWrapper,
    ServerCommands, SplitDeliveryData, TocResponse, UploadDeviceConfigResponse,
};
use prost::Message;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

use super::*;
use crate::download::{
    build_cookie_header, hash_matches, validate_download_url, validate_path_segment,
};

fn assert_send<T: Send>() {}
fn assert_send_sync<T: Send + Sync>() {}
fn assert_send_future<F: Future + Send>(_: F) {}

struct CapturedRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct MockResponse {
    status: u16,
    body: Vec<u8>,
}

impl MockResponse {
    fn ok(body: Vec<u8>) -> Self {
        Self { status: 200, body }
    }

    fn status(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            body: body.into(),
        }
    }
}

async fn spawn_mock_server<F>(
    handler: F,
) -> (
    Url,
    Arc<Mutex<Vec<CapturedRequest>>>,
    tokio::task::JoinHandle<()>,
)
where
    F: Fn(&CapturedRequest) -> MockResponse + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_bg = Arc::clone(&captured);
    let handler = Arc::new(handler);

    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let captured = Arc::clone(&captured_bg);
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let Some(req) = read_http_request(&mut stream).await else {
                    return;
                };
                let resp = handler(&req);
                captured.lock().unwrap().push(req);
                let reason = match resp.status {
                    200 => "OK",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    429 => "Too Many Requests",
                    500 => "Internal Server Error",
                    _ => "Error",
                };
                let header = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp.status,
                    reason,
                    resp.body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&resp.body).await;
                let _ = stream.flush().await;
            });
        }
    });

    let url = Url::parse(&format!("http://{addr}")).unwrap();
    (url, captured, handle)
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<CapturedRequest> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();

    let mut headers = HashMap::new();
    let mut content_length: usize = 0;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if key == "content-length" {
                content_length = val.parse().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }

    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);

    Some(CapturedRequest {
        method,
        target,
        headers,
        body,
    })
}

fn temp_test_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = env::temp_dir().join(format!("gpapi-test-{}-{}-{id}", std::process::id(), tag));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn test_api_at(base_url: Url) -> Gpapi {
    let client = reqwest::Client::builder().build().unwrap();
    let mut api = Gpapi::with_client("px_9a", "user+tag@example.com", client).unwrap();
    api.set_base_url(base_url);
    api
}

#[test]
fn send_sync_and_mixed_string_signatures() {
    assert_send::<Gpapi>();
    assert_send_sync::<GpapiError>();
    assert_send_sync::<DownloadCallback>();

    let api = Gpapi::new("px_9a", String::from("user@example.com")).unwrap();
    assert_eq!(api.email, "user@example.com");

    fn check_futures(api: &'static mut Gpapi) {
        assert_send_future(api.login());
        assert_send_future(api.details("com.example"));
        assert_send_future(api.bulk_details(["com.example"]));
        assert_send_future(api.get_download_info("com.example", None));
        assert_send_future(api.download(
            "com.example",
            None,
            DownloadOptions::default(),
            Path::new("/tmp"),
            None,
        ));
        assert_send_future(api.request_aas_token("oauth2_4/test"));
        assert_send_future(api.accept_tos());
    }
    let _ = check_futures;
}

#[test]
fn all_builtin_devices_load_without_escapes_or_empty_csv_entries() {
    assert!(!builtin_devices::BUILTIN_DEVICES.is_empty());
    for codename in builtin_devices::BUILTIN_DEVICES {
        let api = Gpapi::new(*codename, "test@example.com")
            .unwrap_or_else(|e| panic!("failed to load builtin device '{codename}': {e}"));
        let fp = api
            .device
            .android_checkin
            .build
            .as_ref()
            .and_then(|b| b.id.as_deref())
            .unwrap_or_default();
        assert!(
            !fp.contains(r"\:"),
            "device '{codename}' kept escaped colon in fingerprint: {fp}"
        );
        assert!(
            !api.device
                .device_configuration
                .gl_extension
                .iter()
                .any(String::is_empty),
            "device '{codename}' has empty gl_extension entry"
        );
        assert!(
            !api.device
                .device_configuration
                .native_platform
                .iter()
                .any(String::is_empty),
            "device '{codename}' has empty native_platform entry"
        );
    }

    let err = Gpapi::new("does_not_exist", "test@example.com").unwrap_err();
    assert!(matches!(err.kind(), GpapiErrorKind::InvalidDevice(_)));
}

#[test]
fn custom_device_properties_file_validation_and_parsing() {
    let dir = temp_test_dir("device_props");

    let missing = Gpapi::from_device_properties_file("x", "a@b.com", dir.join("nope.properties"))
        .unwrap_err();
    assert!(matches!(missing.kind(), GpapiErrorKind::IO(_)));

    let props_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("device.properties");
    let api = Gpapi::from_device_properties_file("px_9a", "a@b.com", &props_path).unwrap();
    let fp = api
        .device
        .android_checkin
        .build
        .as_ref()
        .unwrap()
        .id
        .as_deref()
        .unwrap();
    assert!(!fp.contains(r"\:"));

    let unknown =
        Gpapi::from_device_properties_file("missing_section", "a@b.com", &props_path).unwrap_err();
    assert!(matches!(unknown.kind(), GpapiErrorKind::InvalidDevice(_)));

    let bad_path = dir.join("bad.properties");
    fs::write(&bad_path, "[broken]\nBuild.VERSION.SDK_INT=not_a_number\n").unwrap();
    let invalid = Gpapi::from_device_properties_file("broken", "a@b.com", &bad_path).unwrap_err();
    assert!(matches!(invalid.kind(), GpapiErrorKind::InvalidDevice(_)));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn debug_redacts_secrets() {
    let mut api = Gpapi::new("px_9a", "user@example.com").unwrap();
    api.set_aas_token("aas_et/SECRET_AAS_VALUE");
    api.tos_state = TosState::Required(String::from("SECRET_TOS_VALUE"));
    api.dfe_cookie = Some(String::from("SECRET_COOKIE_VALUE"));

    let dbg = format!("{api:?}");
    assert!(!dbg.contains("SECRET_AAS_VALUE"));
    assert!(!dbg.contains("SECRET_TOS_VALUE"));
    assert!(!dbg.contains("SECRET_COOKIE_VALUE"));
    assert!(dbg.contains("[REDACTED]"));

    api.set_auth_token("ya29.SECRET_AUTH_VALUE");
    let dbg2 = format!("{api:?}");
    assert!(!dbg2.contains("SECRET_AUTH_VALUE"));

    let info = DownloadInfo {
        main_apk: None,
        splits: Vec::new(),
        additional_files: Vec::new(),
        dex_metadata: None,
        auth_cookies: vec![(String::from("MarketDA"), String::from("SECRET_DL_COOKIE"))],
    };
    let dbg_info = format!("{info:?}");
    assert!(dbg_info.contains("MarketDA"));
    assert!(dbg_info.contains("[REDACTED]"));
    assert!(!dbg_info.contains("SECRET_DL_COOKIE"));
}

#[test]
fn download_cookies_require_https_and_mark_header_sensitive() {
    let header = build_cookie_header(&[(String::from("MarketDA"), String::from("tok"))])
        .unwrap()
        .unwrap();
    assert!(header.is_sensitive());

    let err = validate_download_url("http://cdn.example.com/app.apk", true).unwrap_err();
    assert!(matches!(err.kind(), GpapiErrorKind::InvalidResponse));
    assert!(validate_download_url("https://cdn.example.com/app.apk", true).is_ok());
    assert!(validate_download_url("http://127.0.0.1/app.apk", false).is_ok());
}

#[test]
fn parse_form_reply_handles_blanks_crlf_and_base64_padding() {
    let parsed = parse_form_reply("FOO=BAR\n\nToken=abc==\r\nSingle=xyz=\r\nBareLine\n=no_key\n");
    assert_eq!(parsed.get("foo").map(String::as_str), Some("BAR"));
    assert_eq!(parsed.get("token").map(String::as_str), Some("abc=="));
    assert_eq!(parsed.get("single").map(String::as_str), Some("xyz="));
    assert_eq!(parsed.len(), 3);
}

#[test]
fn form_encode_percent_encodes_special_chars() {
    let encoded = form_encode(&[
        ("Email", "user+tag@gmail.com"),
        ("Token", "oauth2_4/abc+def==&x=1"),
    ]);
    assert!(encoded.contains("Email=user%2Btag%40gmail.com"));
    assert!(encoded.contains("Token=oauth2_4%2Fabc%2Bdef%3D%3D%26x%3D1"));
}

#[test]
fn error_source_and_permission_denied_mapping() {
    let io_err = GpapiError::from(io::Error::other("disk broke"));
    assert!(io_err.source().is_some());

    let perm_err = GpapiError::from(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
    assert!(matches!(perm_err.kind(), GpapiErrorKind::PermissionDenied));
}

#[test]
fn path_validation_and_hash_matching() {
    assert!(validate_path_segment("com.example.app").is_ok());
    assert!(validate_path_segment("com.example.app.apk").is_ok());
    for bad in ["", ".", "..", "../evil", "a/b", r"a\b", "ok\0bad"] {
        assert!(
            matches!(
                validate_path_segment(bad).unwrap_err().kind(),
                GpapiErrorKind::InvalidPath(_)
            ),
            "expected InvalidPath for {bad:?}"
        );
    }

    let digest = Sha256::digest(b"hello world");
    let hex_digest: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    assert!(hash_matches(&URL_SAFE_NO_PAD.encode(digest), &digest));
    assert!(hash_matches(&STANDARD.encode(digest), &digest));
    assert!(hash_matches(&hex_digest, &digest));
    assert!(!hash_matches(
        &URL_SAFE_NO_PAD.encode(Sha256::digest(b"other")),
        &digest
    ));
}

#[tokio::test]
async fn login_without_credentials_fails_before_network() {
    let (base_url, captured, handle) =
        spawn_mock_server(|_| MockResponse::status(500, b"unexpected")).await;
    let mut api = test_api_at(base_url);

    let err = api.login().await.unwrap_err();
    assert!(matches!(err.kind(), GpapiErrorKind::Authentication));
    assert!(captured.lock().unwrap().is_empty());
    handle.abort();
}

#[tokio::test]
async fn request_aas_token_sends_encoded_body_and_preserves_padding() {
    let (base_url, captured, handle) = spawn_mock_server(|req| {
        assert_eq!(req.method, "POST");
        assert_eq!(req.target, "/auth");
        assert_eq!(
            req.headers.get("content-type").map(String::as_str),
            Some("application/x-www-form-urlencoded")
        );
        let body = String::from_utf8(req.body.clone()).unwrap();
        assert!(body.contains("Email=user%2Btag%40example.com"));
        assert!(body.contains("Token=oauth2_4%2Fabc%2B1%3D%3D"));
        assert!(body.contains("lang=de"));
        assert!(body.contains("device_country=de"));
        MockResponse::ok(b"SID=123\r\nToken=aas_et/padded==\r\n\r\n".to_vec())
    })
    .await;

    let mut api = test_api_at(base_url);
    api.set_locale("de_DE");
    api.request_aas_token("oauth2_4/abc+1==").await.unwrap();
    assert_eq!(api.get_aas_token(), Some("aas_et/padded=="));
    assert_eq!(captured.lock().unwrap().len(), 1);
    handle.abort();
}

#[tokio::test]
async fn login_aas_flow_sends_valid_timestamp_post_body_and_refreshes_token() {
    let auth_calls = Arc::new(AtomicUsize::new(0));
    let auth_calls_bg = Arc::clone(&auth_calls);

    let (base_url, captured, handle) = spawn_mock_server(move |req| match req.target.as_str() {
        "/checkin" => {
            let checkin_req = AndroidCheckinRequest::decode(req.body.as_slice()).unwrap();
            let ts = checkin_req
                .checkin
                .unwrap()
                .build
                .unwrap()
                .timestamp
                .unwrap();
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64;
            assert!(
                (now - ts).abs() < 60,
                "checkin timestamp {ts} should be close to current unix seconds {now}"
            );
            MockResponse::ok(
                AndroidCheckinResponse {
                    android_id: Some(0x1234abcd),
                    device_checkin_consistency_token: Some("consistency-tok".into()),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
        }
        "/fdfe/uploadDeviceConfig" => MockResponse::ok(
            ResponseWrapper {
                payload: Some(Payload {
                    upload_device_config_response: Some(UploadDeviceConfigResponse {
                        upload_device_config_token: Some("cfg-tok".into()),
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
        "/auth" => {
            assert_eq!(req.method, "POST");
            assert_eq!(
                req.headers.get("content-type").map(String::as_str),
                Some("application/x-www-form-urlencoded")
            );
            let body = String::from_utf8(req.body.clone()).unwrap();
            assert!(body.contains("Token=aas_secret%2B1"));
            let n = auth_calls_bg.fetch_add(1, Ordering::SeqCst) + 1;
            MockResponse::ok(format!("Auth=ya29.token_{n}==\n").into_bytes())
        }
        "/fdfe/toc" => MockResponse::ok(
            ResponseWrapper {
                payload: Some(Payload {
                    toc_response: Some(TocResponse {
                        cookie: Some("dfe-cookie-1".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
        other => MockResponse::status(404, format!("unexpected {other}")),
    })
    .await;

    let mut api = test_api_at(base_url);
    api.set_aas_token("aas_secret+1");
    api.login().await.unwrap();
    assert_eq!(api.get_auth_token(), Some("ya29.token_1=="));

    api.login().await.unwrap();
    assert_eq!(api.get_auth_token(), Some("ya29.token_2=="));
    assert_eq!(auth_calls.load(Ordering::SeqCst), 2);
    assert!(captured
        .lock()
        .unwrap()
        .iter()
        .all(|r| !r.target.contains("Token=")));
    handle.abort();
}

#[tokio::test]
async fn tos_flow_accepts_and_retries_toc_without_replaying_accept() {
    let toc_calls = Arc::new(AtomicUsize::new(0));
    let toc_calls_bg = Arc::clone(&toc_calls);
    let accept_calls = Arc::new(AtomicUsize::new(0));
    let accept_calls_bg = Arc::clone(&accept_calls);

    let (base_url, _captured, handle) = spawn_mock_server(move |req| match req.target.as_str() {
        "/checkin" => MockResponse::ok(
            AndroidCheckinResponse {
                android_id: Some(42),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
        "/fdfe/uploadDeviceConfig" => MockResponse::ok(
            ResponseWrapper {
                payload: Some(Payload {
                    upload_device_config_response: Some(UploadDeviceConfigResponse {
                        upload_device_config_token: Some("cfg".into()),
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
        "/fdfe/toc" => {
            let n = toc_calls_bg.fetch_add(1, Ordering::SeqCst);
            if n == 1 {
                return MockResponse::status(500, b"transient toc failure");
            }
            let toc = if n == 0 {
                TocResponse {
                    tos_token: Some("tos+tok=1".into()),
                    tos_content: Some("Please accept".into()),
                    ..Default::default()
                }
            } else {
                TocResponse {
                    cookie: Some("fresh-dfe-cookie".into()),
                    ..Default::default()
                }
            };
            MockResponse::ok(
                ResponseWrapper {
                    payload: Some(Payload {
                        toc_response: Some(toc),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
        }
        "/fdfe/acceptTos" => {
            accept_calls_bg.fetch_add(1, Ordering::SeqCst);
            assert_eq!(
                req.headers.get("content-type").map(String::as_str),
                Some("application/x-www-form-urlencoded")
            );
            let body = String::from_utf8(req.body.clone()).unwrap();
            assert!(body.contains("tost=tos%2Btok%3D1"));
            assert!(body.contains("toscme=false"));
            MockResponse::ok(
                ResponseWrapper {
                    payload: Some(Payload {
                        accept_tos_response: Some(AcceptTosResponse {}),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
        }
        other => MockResponse::status(404, format!("unexpected {other}")),
    })
    .await;

    let mut api = test_api_at(base_url);
    api.set_auth_token("ya29.external");
    let err = api.login().await.unwrap_err();
    assert!(matches!(err.kind(), GpapiErrorKind::TermsOfService));

    let err_toc = api.accept_tos().await.unwrap_err();
    assert!(matches!(
        err_toc.kind(),
        GpapiErrorKind::HttpStatus { status: 500, .. }
    ));
    assert!(matches!(api.tos_state, TosState::AcceptedPendingToc));

    api.accept_tos().await.unwrap();
    assert_eq!(accept_calls.load(Ordering::SeqCst), 1);
    assert_eq!(api.dfe_cookie.as_deref(), Some("fresh-dfe-cookie"));
    assert!(matches!(api.tos_state, TosState::None));
    handle.abort();
}

#[tokio::test]
async fn http_status_and_server_error_messages_are_typed() {
    let (base_url, _captured, handle) = spawn_mock_server(|req| {
        if req.target.starts_with("/fdfe/details?doc=rate.limited") {
            MockResponse::status(429, b"Too many requests")
        } else if req.target.starts_with("/fdfe/details?doc=server.err") {
            MockResponse::ok(
                ResponseWrapper {
                    payload: None,
                    commands: Some(ServerCommands {
                        display_error_message: Some("Item not found".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
        } else if req.target == "/fdfe/bulkDetails" {
            assert_eq!(
                req.headers.get("content-type").map(String::as_str),
                Some("application/x-protobuf")
            );
            let decoded = BulkDetailsRequest::decode(req.body.as_slice()).unwrap();
            assert_eq!(decoded.doc_id, vec!["com.a", "com.b"]);
            MockResponse::ok(
                ResponseWrapper {
                    payload: Some(Payload {
                        bulk_details_response: Some(BulkDetailsResponse {
                            entry: vec![BulkDetailsEntry::default()],
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
        } else if req.target == "/auth" {
            MockResponse::ok(b"Error=BadAuthentication\n".to_vec())
        } else {
            MockResponse::ok(
                ResponseWrapper {
                    payload: Some(Payload {
                        details_response: Some(DetailsResponse::default()),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .encode_to_vec(),
            )
        }
    })
    .await;

    let mut api = test_api_at(base_url);
    api.set_auth_token("ya29.test");

    let err429 = api.details("rate.limited").await.unwrap_err();
    assert!(matches!(
        err429.kind(),
        GpapiErrorKind::HttpStatus { status: 429, .. }
    ));

    let err_srv = api.details("server.err").await.unwrap_err();
    assert!(matches!(
        err_srv.kind(),
        GpapiErrorKind::ServerMessage(msg) if msg == "Item not found"
    ));

    let bulk = api
        .bulk_details(vec![String::from("com.a"), String::from("com.b")])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bulk.entry.len(), 1);

    let err_auth = api.request_auth_token("bad-aas").await.unwrap_err();
    assert!(matches!(err_auth.kind(), GpapiErrorKind::Authentication));
    handle.abort();
}

#[tokio::test]
async fn download_streams_with_cookies_checksums_progress_and_atomic_cleanup() {
    let main_bytes = b"MAIN_APK_CONTENT_0123456789".to_vec();
    let split_bytes = b"SPLIT_CONFIG_ARM64_CONTENT".to_vec();
    let obb_bytes = b"OBB_EXPANSION_BYTES".to_vec();
    let dm_bytes = b"DEX_METADATA_BYTES".to_vec();

    let main_sha256 = URL_SAFE_NO_PAD.encode(Sha256::digest(&main_bytes));
    let split_sha256 = URL_SAFE_NO_PAD.encode(Sha256::digest(&split_bytes));
    let obb_sha1 = URL_SAFE_NO_PAD.encode(Sha1::digest(&obb_bytes));
    let dm_sha256 = URL_SAFE_NO_PAD.encode(Sha256::digest(&dm_bytes));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_str = format!("http://{addr}");
    let base_url = Url::parse(&base_str).unwrap();

    let main_c = main_bytes.clone();
    let split_c = split_bytes.clone();
    let obb_c = obb_bytes.clone();
    let dm_c = dm_bytes.clone();
    let base_for_handler = base_str.clone();

    let handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let main_c = main_c.clone();
            let split_c = split_c.clone();
            let obb_c = obb_c.clone();
            let dm_c = dm_c.clone();
            let main_sha256 = main_sha256.clone();
            let split_sha256 = split_sha256.clone();
            let obb_sha1 = obb_sha1.clone();
            let dm_sha256 = dm_sha256.clone();
            let base_for_handler = base_for_handler.clone();

            tokio::spawn(async move {
                let Some(req) = read_http_request(&mut stream).await else {
                    return;
                };
                let resp = if req.target.starts_with("/fdfe/purchase?") {
                    MockResponse::ok(
                        ResponseWrapper {
                            payload: Some(Payload {
                                buy_response: Some(BuyResponse {
                                    encoded_delivery_token: Some("dtok-1".into()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }
                        .encode_to_vec(),
                    )
                } else if req.target.starts_with("/fdfe/delivery?") {
                    let is_bad_hash = req.target.contains("doc=com.bad.hash");
                    let is_traversal = req.target.contains("doc=com.bad.split");
                    let is_http_cookie = req.target.contains("doc=com.http.cookie");
                    let split_name = if is_traversal {
                        "../../escape"
                    } else {
                        "config.arm64"
                    };
                    let apk_sha = if is_bad_hash {
                        URL_SAFE_NO_PAD.encode(Sha256::digest(b"WRONG"))
                    } else {
                        main_sha256
                    };
                    let auth_cookies = if is_http_cookie {
                        vec![HttpCookie {
                            name: Some("MarketDA".into()),
                            value: Some("secret_cookie".into()),
                        }]
                    } else {
                        Vec::new()
                    };
                    MockResponse::ok(
                        ResponseWrapper {
                            payload: Some(Payload {
                                delivery_response: Some(DeliveryResponse {
                                    status: Some(1),
                                    app_delivery_data: Some(AndroidAppDeliveryData {
                                        download_size: Some(main_c.len() as i64),
                                        sha256: Some(apk_sha),
                                        download_url: Some(format!("{base_for_handler}/cdn/main")),
                                        split_delivery_data: vec![SplitDeliveryData {
                                            name: Some(split_name.into()),
                                            download_size: Some(split_c.len() as i64),
                                            sha256: Some(split_sha256),
                                            download_url: Some(format!(
                                                "{base_for_handler}/cdn/split"
                                            )),
                                            ..Default::default()
                                        }],
                                        additional_file: vec![AppFileMetadata {
                                            file_type: Some(0),
                                            version_code: Some(10),
                                            size: Some(obb_c.len() as i64),
                                            sha1: Some(obb_sha1),
                                            download_url: Some(format!(
                                                "{base_for_handler}/cdn/obb"
                                            )),
                                            ..Default::default()
                                        }],
                                        dex_metadata: Some(DexMetadata {
                                            download_size: Some(dm_c.len() as i64),
                                            sha256: Some(dm_sha256),
                                            download_url: Some(format!(
                                                "{base_for_handler}/cdn/dm"
                                            )),
                                        }),
                                        download_auth_cookie: auth_cookies,
                                        ..Default::default()
                                    }),
                                }),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }
                        .encode_to_vec(),
                    )
                } else if req.target.starts_with("/cdn/") {
                    assert!(!req.headers.contains_key("cookie"));
                    match req.target.as_str() {
                        "/cdn/main" => MockResponse::ok(main_c),
                        "/cdn/split" => MockResponse::ok(split_c),
                        "/cdn/obb" => MockResponse::ok(obb_c),
                        "/cdn/dm" => MockResponse::ok(dm_c),
                        _ => MockResponse::status(404, b"missing"),
                    }
                } else {
                    MockResponse::status(404, b"unknown")
                };

                let header = format!(
                    "HTTP/1.1 {} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp.status,
                    resp.body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&resp.body).await;
                let _ = stream.flush().await;
            });
        }
    });

    let mut api = test_api_at(base_url);
    api.set_auth_token("ya29.dl");

    let dst = temp_test_dir("download");
    let reported: Arc<Mutex<HashMap<String, u64>>> = Arc::new(Mutex::new(HashMap::new()));
    let reported_cb = Arc::clone(&reported);
    let cb: DownloadCallback = Box::new(move |name, _total| {
        let reported_inner = Arc::clone(&reported_cb);
        Box::new(move |pos| {
            reported_inner.lock().unwrap().insert(name.clone(), pos);
        })
    });

    api.download(
        "com.good.app",
        Some(10),
        DownloadOptions::default(),
        &dst,
        Some(&cb),
    )
    .await
    .unwrap();

    let pkg_dir = dst.join("com.good.app");
    assert_eq!(
        fs::read(pkg_dir.join("com.good.app.apk")).unwrap(),
        main_bytes
    );
    assert_eq!(
        fs::read(pkg_dir.join("com.good.app.config.arm64.apk")).unwrap(),
        split_bytes
    );
    assert_eq!(
        fs::read(pkg_dir.join("main.10.com.good.app.obb")).unwrap(),
        obb_bytes
    );
    assert_eq!(fs::read(pkg_dir.join("com.good.app.dm")).unwrap(), dm_bytes);
    assert_eq!(reported.lock().unwrap().len(), 4);

    let err_hash = api
        .download(
            "com.bad.hash",
            Some(10),
            DownloadOptions::default(),
            &dst,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_hash.kind(),
        GpapiErrorKind::ChecksumMismatch { .. }
    ));
    assert!(!dst.join("com.bad.hash").exists());

    let err_split = api
        .download(
            "com.bad.split",
            Some(10),
            DownloadOptions::default(),
            &dst,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err_split.kind(), GpapiErrorKind::InvalidPath(_)));
    assert!(!dst.join("com.bad.split").exists());

    let err_http_cookie = api
        .download(
            "com.http.cookie",
            Some(10),
            DownloadOptions::default(),
            &dst,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err_http_cookie.kind(),
        GpapiErrorKind::InvalidResponse
    ));
    assert!(!dst.join("com.http.cookie").exists());

    let err_pkg = api
        .download(
            "../escape",
            Some(10),
            DownloadOptions::default(),
            &dst,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err_pkg.kind(), GpapiErrorKind::InvalidPath(_)));

    let _ = fs::remove_dir_all(&dst);
    handle.abort();
}

#[tokio::test]
async fn concurrent_single_file_downloads_use_isolated_staging_files() {
    let payload_a = vec![b'A'; 128 * 1024];
    let payload_b = vec![b'B'; 128 * 1024];
    let sha_a = URL_SAFE_NO_PAD.encode(Sha256::digest(&payload_a));
    let sha_b = URL_SAFE_NO_PAD.encode(Sha256::digest(&payload_b));

    let p_a = payload_a.clone();
    let p_b = payload_b.clone();
    let (base_url, _captured, handle) = spawn_mock_server(move |req| match req.target.as_str() {
        "/a.apk" => MockResponse::ok(p_a.clone()),
        "/b.apk" => MockResponse::ok(p_b.clone()),
        _ => MockResponse::status(404, b"missing"),
    })
    .await;

    let client = reqwest::Client::builder().build().unwrap();
    let dst = temp_test_dir("concurrent_dl");
    let info_a = DownloadInfo {
        main_apk: Some(DownloadFile {
            name: String::from("com.race.app.apk"),
            url: format!("{base_url}a.apk"),
            sha256: Some(sha_a),
            sha1: None,
            size: Some(payload_a.len() as u64),
        }),
        splits: Vec::new(),
        additional_files: Vec::new(),
        dex_metadata: None,
        auth_cookies: Vec::new(),
    };
    let info_b = DownloadInfo {
        main_apk: Some(DownloadFile {
            name: String::from("com.race.app.apk"),
            url: format!("{base_url}b.apk"),
            sha256: Some(sha_b),
            sha1: None,
            size: Some(payload_b.len() as u64),
        }),
        splits: Vec::new(),
        additional_files: Vec::new(),
        dex_metadata: None,
        auth_cookies: Vec::new(),
    };

    let (res_a, res_b) = tokio::join!(
        crate::download::download_package(
            &client,
            "com.race.app",
            info_a,
            DownloadOptions::default(),
            &dst,
            None,
        ),
        crate::download::download_package(
            &client,
            "com.race.app",
            info_b,
            DownloadOptions::default(),
            &dst,
            None,
        ),
    );

    let (ok_count, exists_count) = [res_a, res_b]
        .into_iter()
        .fold((0, 0), |(ok, ex), r| match r {
            Ok(()) => (ok + 1, ex),
            Err(e) if matches!(e.kind(), GpapiErrorKind::FileExists) => (ok, ex + 1),
            Err(e) => panic!("unexpected error: {e}"),
        });
    assert_eq!(ok_count, 1);
    assert_eq!(exists_count, 1);

    let written = fs::read(dst.join("com.race.app.apk")).unwrap();
    assert!(written == payload_a || written == payload_b);
    let entries: Vec<_> = fs::read_dir(&dst)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries.len(), 1);

    let _ = fs::remove_dir_all(&dst);
    handle.abort();
}

#[test]
fn test_protobuf() {
    let bdr = BulkDetailsRequest {
        doc_id: vec!["test".to_string()],
        include_child_docs: Some(true),
        ..Default::default()
    };
    assert_eq!(bdr.doc_id, vec!["test".to_string()]);
    assert_eq!(bdr.include_child_docs, Some(true));
}

#[tokio::test]
#[ignore = "requires EMAIL and OAUTH_TOKEN env vars"]
async fn live_request_aas_token() {
    let email = env::var("EMAIL").expect("EMAIL not set");
    let oauth_token = env::var("OAUTH_TOKEN").expect("OAUTH_TOKEN not set");
    let mut api = Gpapi::new("ad_g3_pro", &email).unwrap();
    api.request_aas_token(&oauth_token).await.unwrap();
    assert!(api.get_aas_token().is_some());
}

#[tokio::test]
#[ignore = "requires EMAIL and AAS_TOKEN env vars"]
async fn live_login_and_queries() {
    let email = env::var("EMAIL").expect("EMAIL not set");
    let aas_token = env::var("AAS_TOKEN").expect("AAS_TOKEN not set");
    let mut api = Gpapi::new("px_9a", &email).unwrap();
    api.set_aas_token(&aas_token);
    api.login().await.unwrap();
    assert!(api.get_auth_token().is_some());
    assert!(api.details("com.viber.voip").await.is_ok());
    assert!(api
        .bulk_details(["com.viber.voip", "com.instagram.android"])
        .await
        .is_ok());
    assert!(api.get_download_info("com.viber.voip", None).await.is_ok());
}
