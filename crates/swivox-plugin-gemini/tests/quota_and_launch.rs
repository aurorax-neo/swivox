//! Gemini 插件原生 HTTP/2 gRPC 额度查询（`RobinService/GetUsageInfo` + `GetUserStatus`）、
//! HTTP CONNECT 代理隧道、`0..=1` 比例解码及 macOS `Gemini.app` 无崩溃 LaunchServices 启动测试。

use bytes::Bytes;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use swivox_plugin_gemini::process::{build_gemini_launch_args, build_macos_open_gemini_args};
use swivox_plugin_gemini::quota::{
    decode_get_usage_info_response, decode_get_user_status_tier, fetch_native_gemini_quota,
    frame_grpc_unary_message, set_robin_grpc_origin_for_tests,
};

fn push_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        if (v & !0x7f) == 0 {
            out.push(v as u8);
            break;
        }
        out.push(((v & 0x7f) as u8) | 0x80);
        v >>= 7;
    }
}

fn push_len_field(out: &mut Vec<u8>, field_num: u64, payload: &[u8]) {
    push_varint(out, (field_num << 3) | 2);
    push_varint(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

fn encode_timestamp(secs: u64) -> Vec<u8> {
    let mut ts = Vec::new();
    push_varint(&mut ts, 1 << 3);
    push_varint(&mut ts, secs);
    ts
}

fn encode_gxu_row(pct_used_fraction: f32, reset_secs: u64, label: &str) -> Vec<u8> {
    let mut gxu = Vec::new();
    let ts = encode_timestamp(reset_secs);
    push_len_field(&mut gxu, 1, &ts);
    push_varint(&mut gxu, (2 << 3) | 5);
    gxu.extend_from_slice(&pct_used_fraction.to_le_bytes());
    push_len_field(&mut gxu, 3, label.as_bytes());
    gxu
}

#[test]
fn decodes_fractional_multi_row_usage_info_and_user_status_subscription_tier() {
    // 模拟真实上游响应：单个 root.3 group 内包含多条 repeated field 2 (GxuPool)，
    // 且 pct_used 为 0.0 ..= 1.0 IEEE-754 float32 比例（0.24 => 24% 已用 / 76% 剩余）
    let mut group = Vec::new();
    let row_5h = encode_gxu_row(0.24, 1_900_018_000, "Current usage");
    let row_7d = encode_gxu_row(0.02, 1_900_600_000, "Weekly limit");
    push_len_field(&mut group, 2, &row_5h);
    push_len_field(&mut group, 2, &row_7d);

    let mut usage_resp = Vec::new();
    // 上游 GetUsageInfo.user_tier 可能对免费号也误报 TIER1(2)
    push_varint(&mut usage_resp, 2 << 3);
    push_varint(&mut usage_resp, 2);
    push_len_field(&mut usage_resp, 3, &group);

    let decoded = decode_get_usage_info_response(&usage_resp).expect("decode multi-row fraction");
    let w5 = decoded.five_hour.expect("5h window");
    assert!(
        (w5.used_percent - 24.0).abs() < 0.05,
        "expected ~24% used, got {}",
        w5.used_percent
    );
    assert!(
        (w5.remaining_percent - 76.0).abs() < 0.05,
        "expected ~76% remaining, got {}",
        w5.remaining_percent
    );
    assert_eq!(w5.reset_at, Some(1_900_018_000));

    let w7 = decoded.weekly.expect("7d window");
    assert!(
        (w7.used_percent - 2.0).abs() < 0.05,
        "expected ~2% used, got {}",
        w7.used_percent
    );
    assert!(
        (w7.remaining_percent - 98.0).abs() < 0.05,
        "expected ~98% remaining, got {}",
        w7.remaining_percent
    );

    // GetUserStatusResponse field 21 = 1 (BASIC_USER => FREE) / 3 (TIER2 => ULTRA)
    let mut status_free = Vec::new();
    push_varint(&mut status_free, 21 << 3);
    push_varint(&mut status_free, 1);
    assert_eq!(
        decode_get_user_status_tier(&status_free).unwrap(),
        Some(("FREE", "BASIC_USER"))
    );

    let mut status_ultra = Vec::new();
    push_varint(&mut status_ultra, 21 << 3);
    push_varint(&mut status_ultra, 3);
    assert_eq!(
        decode_get_user_status_tier(&status_ultra).unwrap(),
        Some(("ULTRA", "TIER2"))
    );
}

#[tokio::test]
async fn fetch_native_gemini_quota_speaks_http2_grpc_over_http_connect_proxy() {
    // 1. 启动本地 HTTP/2 gRPC 模拟上游服务，严格断言无 `/$rpc` 前缀、`application/grpc` 与 5 字节 gRPC 帧
    let grpc_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let grpc_addr = grpc_listener.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((tcp, _)) = grpc_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut h2_conn = h2::server::handshake(tcp).await.expect("h2 server handshake");
                while let Some(req_res) = h2_conn.accept().await {
                    let (req, mut respond) = req_res.expect("h2 accept request");
                    assert_eq!(req.method(), http::Method::POST);
                    assert_eq!(
                        req.headers()
                            .get("content-type")
                            .and_then(|v| v.to_str().ok()),
                        Some("application/grpc")
                    );
                    assert_eq!(
                        req.headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok()),
                        Some("Bearer ya29.test_native_token")
                    );

                    let path = req.uri().path().to_string();
                    let mut body = req.into_body();
                    let mut req_bytes = Vec::new();
                    while let Some(chunk) = body.data().await {
                        let data = chunk.unwrap();
                        let _ = body.flow_control().release_capacity(data.len());
                        req_bytes.extend_from_slice(&data);
                    }

                    let resp_payload = match path.as_str() {
                        "/assistant.mobile.robin.RobinService/GetUsageInfo" => {
                            assert_eq!(req_bytes, vec![0, 0, 0, 0, 0]);
                            let mut group = Vec::new();
                            push_varint(&mut group, 1 << 3);
                            push_varint(&mut group, 1);
                            push_len_field(
                                &mut group,
                                2,
                                &encode_gxu_row(0.35, 1_900_050_000, "5-hour limit"),
                            );
                            let mut group_w = Vec::new();
                            push_varint(&mut group_w, 1 << 3);
                            push_varint(&mut group_w, 2);
                            push_len_field(
                                &mut group_w,
                                2,
                                &encode_gxu_row(0.10, 1_900_700_000, "Weekly limit"),
                            );
                            let mut out = Vec::new();
                            push_len_field(&mut out, 3, &group);
                            push_len_field(&mut out, 3, &group_w);
                            out
                        }
                        "/assistant.mobile.robin.RobinService/GetUserStatus" => {
                            // 必须包含 5 字节 gRPC 头部及非空 RequestMetadata (含 capability 529)
                            assert!(req_bytes.len() > 5);
                            assert_eq!(req_bytes[0], 0);
                            let mut out = Vec::new();
                            push_varint(&mut out, 21 << 3);
                            push_varint(&mut out, 2); // TIER1 => PRO
                            out
                        }
                        other => panic!("unexpected gRPC path: {other}"),
                    };

                    let framed = frame_grpc_unary_message(&resp_payload);
                    let response = http::Response::builder()
                        .status(200)
                        .header("content-type", "application/grpc")
                        .body(())
                        .unwrap();
                    let mut send = respond.send_response(response, false).unwrap();
                    send.send_data(Bytes::from(framed), false).unwrap();
                    let mut trailers = http::HeaderMap::new();
                    trailers.insert("grpc-status", "0".parse().unwrap());
                    send.send_trailers(trailers).unwrap();
                }
            });
        }
    });

    // 2. 启动本地 HTTP CONNECT 代理，模拟本机 Clash 127.0.0.1:7890
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_task = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut client, _)) = proxy_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = client.read(&mut buf).await.unwrap();
                let head = String::from_utf8_lossy(&buf[..n]);
                assert!(
                    head.starts_with(&format!("CONNECT 127.0.0.1:{} HTTP/1.1", grpc_addr.port())),
                    "unexpected CONNECT request: {head}"
                );
                client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .unwrap();
                let mut upstream = tokio::net::TcpStream::connect(grpc_addr).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            });
        }
    });

    let prev_origin =
        set_robin_grpc_origin_for_tests(Some(format!("http://127.0.0.1:{}", grpc_addr.port())));
    let proxy_url = format!("http://127.0.0.1:{}", proxy_addr.port());
    let snap_res = fetch_native_gemini_quota("ya29.test_native_token", Some(&proxy_url)).await;
    set_robin_grpc_origin_for_tests(prev_origin);

    let snap = snap_res.expect("HTTP/2 gRPC quota fetch over CONNECT proxy should succeed");
    assert_eq!(snap.subscription_tier, "PRO");
    assert_eq!(snap.raw_tier_name.as_deref(), Some("TIER1"));
    let w5 = snap.five_hour.expect("5h quota");
    assert!((w5.used_percent - 35.0).abs() < 0.05);
    assert!((w5.remaining_percent - 65.0).abs() < 0.05);
    let w7 = snap.weekly.expect("7d quota");
    assert!((w7.used_percent - 10.0).abs() < 0.05);
    assert!((w7.remaining_percent - 90.0).abs() < 0.05);

    server_task.abort();
    proxy_task.abort();
}

#[tokio::test]
async fn fetch_native_gemini_quota_surfaces_grpc_unauthenticated_trailer_error() {
    let grpc_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let grpc_addr = grpc_listener.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        if let Ok((tcp, _)) = grpc_listener.accept().await {
            let mut h2_conn = h2::server::handshake(tcp).await.unwrap();
            while let Some(Ok((_req, mut respond))) = h2_conn.accept().await {
                let response = http::Response::builder()
                    .status(200)
                    .header("content-type", "application/grpc")
                    .body(())
                    .unwrap();
                let mut send = respond.send_response(response, false).unwrap();
                let mut trailers = http::HeaderMap::new();
                trailers.insert("grpc-status", "16".parse().unwrap());
                trailers.insert("grpc-message", "Unauthenticated".parse().unwrap());
                send.send_trailers(trailers).unwrap();
            }
        }
    });

    let prev_origin =
        set_robin_grpc_origin_for_tests(Some(format!("http://127.0.0.1:{}", grpc_addr.port())));
    let err = fetch_native_gemini_quota("ya29.expired", Some("direct"))
        .await
        .expect_err("grpc-status 16 must fail closed");
    set_robin_grpc_origin_for_tests(prev_origin);

    let msg = format!("{err:#}");
    assert!(
        msg.contains("鉴权失败") || msg.contains("重新授权"),
        "expected auth hint in error, got: {msg}"
    );
    server_task.abort();
}

#[test]
fn gemini_launch_never_injects_crashing_refresh_token_flag_and_uses_launchservices_env() {
    // 铁律：PROD 版 Gemini.app 传入 --refresh_token= 会触发 argo_lib.cc:121
    // "Encryption cannot be disabled in PROD builds" -> abort() (SIGABRT)
    assert!(
        build_gemini_launch_args(Some("1//0g_should_never_be_passed_on_cli")).is_empty(),
        "PROD Gemini.app must never receive --refresh_token on argv"
    );

    let proxy_args =
        build_macos_open_gemini_args("/Applications/Gemini.app", Some("http://127.0.0.1:7890"));
    assert_eq!(proxy_args[0], "-a");
    assert_eq!(proxy_args[1], "/Applications/Gemini.app");
    assert!(proxy_args.iter().any(|a| a == "HTTP_PROXY=http://127.0.0.1:7890"));
    assert!(proxy_args.iter().any(|a| a == "HTTPS_PROXY=http://127.0.0.1:7890"));
    assert!(proxy_args.iter().any(|a| a == "ALL_PROXY=http://127.0.0.1:7890"));
    assert!(
        !proxy_args
            .iter()
            .any(|a| a.contains("GRPC_ADDRESS_HTTP_PROXY") || a.contains("refresh_token")),
        "must not contain crashing flags or bogus GRPC_ADDRESS_HTTP_PROXY: {proxy_args:?}"
    );

    let direct_args = build_macos_open_gemini_args("/Applications/Gemini.app", Some("direct"));
    assert!(direct_args.iter().any(|a| a == "NO_PROXY=*"));
    let len = proxy_args.len();
    assert_eq!(
        &proxy_args[len - 2..],
        &["--args".to_string(), "--full".to_string()],
        "must pass --args --full so Gemini.app opens its full main/login window in foreground"
    );
}
