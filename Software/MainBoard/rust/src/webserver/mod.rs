//offer ota and config mode

mod backup_manager;
mod get_json;
mod get_log;
mod get_static;
mod ota;
mod post_json;

use crate::fat_error::{FatError, FatResult};
use crate::webserver::backup_manager::{backup_config, backup_info, get_backup_config};
use crate::webserver::get_json::{
    delete_save, get_battery_state, get_config, get_live_moisture, get_log_localization_config,
    get_firmware_info_web, get_solar_state, get_time, get_timezones, list_saves, tank_info,
    get_wifi_details,
};
use crate::webserver::get_log::{get_live_log, get_log};
use crate::webserver::get_static::{serve_bundle, serve_favicon, serve_index};
use crate::webserver::ota::ota_operations;
use crate::webserver::post_json::{
    board_test, can_power, detect_sensors, fertilizer_pump_test, night_lamp_test, pump_test,
    set_config, wifi_scan, write_time,
};
use crate::{bail, BOARD_ACCESS};
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt::{Debug, Display};
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::result::Result::Ok;
use core::sync::atomic::{AtomicBool, Ordering};
use edge_http::io::server::{Connection, Handler, Server};
use edge_http::Method;
use edge_nal::io::{Read, Write};
use edge_nal::TcpBind;
use edge_nal_embassy::{Tcp, TcpBuffers};
use embassy_net::Stack;
use embassy_time::Instant;
use log::{error, info};

struct HTTPRequestRouter {
    reboot_now: Arc<AtomicBool>,
}

impl Handler for HTTPRequestRouter {
    type Error<E: Debug> = FatError;
    async fn handle<'a, T, const N: usize>(
        &self,
        _task_id: impl Display + Copy,
        conn: &mut Connection<'a, T, N>,
    ) -> Result<(), FatError>
    where
        T: Read + Write,
    {
        let start = Instant::now();
        let headers = conn.headers()?;

        let method = headers.method;
        let path = headers.path;

        let status = if path == "/ota" {
            ota_operations(conn, method).await.map_err(|e| {
                error!("Error handling ota: {e}");
                e
            })?
        } else {
            match method {
                Method::Get => match path {
                    "/favicon.ico" => serve_favicon(conn).await?,
                    "/" => serve_index(conn).await?,
                    "/bundle.js" => serve_bundle(conn).await?,
                    "/log" => get_log(conn).await?,
                    "/get_backup_config" => get_backup_config(conn).await?,
                    &_ => {
                        let json = match path {
                            "/firmware_info" => Some(get_firmware_info_web(conn).await),
                            "/time" => Some(get_time(conn).await),
                            "/battery" => Some(get_battery_state(conn).await),
                            "/solar" => Some(get_solar_state(conn).await),
                            "/log_localization" => Some(get_log_localization_config(conn).await),
                            "/tank" => Some(tank_info(conn).await),
                            "/backup_info" => Some(backup_info(conn).await),
                            "/timezones" => Some(get_timezones().await),
                            "/moisture" => Some(get_live_moisture(conn).await),
                            "/list_saves" => Some(list_saves(conn).await),
                            "/wifi_details" => Some(get_wifi_details(conn).await),
                            // /live_log accepts an optional ?after=N query parameter
                            p if p == "/live_log" || p.starts_with("/live_log?") => {
                                let after: Option<u64> = p
                                    .find("after=")
                                    .and_then(|pos| p[pos + 6..].split('&').next())
                                    .and_then(|s| s.parse().ok());
                                Some(get_live_log(after).await)
                            }
                            // /get_config accepts an optional ?saveidx=N query parameter
                            p if p == "/get_config" || p.starts_with("/get_config?") => {
                                let saveidx: Option<usize> = p
                                    .find("saveidx=")
                                    .and_then(|pos| p[pos + 8..].split('&').next())
                                    .and_then(|s| s.parse().ok());
                                Some(get_config(conn, saveidx).await)
                            }
                            _ => None,
                        };
                        match json {
                            None => None,
                            Some(json) => Some(handle_json(conn, json).await?),
                        }
                    }
                },
                Method::Post => {
                    let json = match path {
                        "/wifiscan" => Some(wifi_scan(conn).await),
                        "/set_config" => Some(set_config(conn).await),
                        "/time" => Some(write_time(conn).await),
                        "/backup_config" => Some(backup_config(conn).await),
                        "/pumptest" => Some(pump_test(conn).await),
                        "/can_power" => Some(can_power(conn).await),
                        "/lamptest" => Some(night_lamp_test(conn).await),
                        "/fertilizerpumptest" => Some(fertilizer_pump_test(conn).await),
                        "/boardtest" => Some(board_test().await),
                        "/detect_sensors" => Some(detect_sensors(conn).await),
                        "/reboot" => {
                            let mut board = BOARD_ACCESS.get().await.lock().await;
                            board.board_hal.get_esp().set_restart_to_conf(true);
                            self.reboot_now.store(true, Ordering::Relaxed);
                            Some(Ok(None))
                        }
                        "/exit" => {
                            let mut board = BOARD_ACCESS.get().await.lock().await;
                            board.board_hal.get_esp().set_restart_to_conf(false);
                            self.reboot_now.store(true, Ordering::Relaxed);
                            Some(Ok(None))
                        }
                        _ => None,
                    };
                    match json {
                        None => None,
                        Some(json) => Some(handle_json(conn, json).await?),
                    }
                }
                Method::Delete => {
                    // DELETE /delete_save?idx=N
                    let json = if path == "/delete_save" || path.starts_with("/delete_save?") {
                        let idx: Option<usize> = path
                            .find("idx=")
                            .and_then(|pos| path[pos + 4..].split('&').next())
                            .and_then(|s| s.parse().ok());
                        match idx {
                            Some(idx) => Some(delete_save(conn, idx).await),
                            None => Some(Err(FatError::String {
                                error: "missing idx parameter".into(),
                            })),
                        }
                    } else {
                        None
                    };
                    match json {
                        None => None,
                        Some(json) => Some(handle_json(conn, json).await?),
                    }
                }
                Method::Options | Method::Head | Method::Put => None,
                _ => None,
            }
        };
        let code = match status {
            None => {
                conn.initiate_response(404, Some("Not found"), &[]).await?;
                404
            }
            Some(code) => code,
        };

        conn.complete().await?;
        let response_time = Instant::now().duration_since(start).as_millis();

        info!("\"{method} {path}\" {code} {response_time}ms");
        Ok(())
    }
}

async fn read_up_to_bytes_from_request<T, const N: usize>(
    request: &mut Connection<'_, T, N>,
    limit: Option<usize>,
) -> FatResult<Vec<u8>>
where
    T: Read + Write,
{
    let max_read = limit.unwrap_or(1024);
    let mut data_store = Vec::new();
    let mut total_read = 0;
    loop {
        let left = max_read - total_read;
        let mut buf = [0_u8; 64];
        let s_buf = if buf.len() <= left {
            &mut buf
        } else {
            &mut buf[0..left]
        };
        let read = request.read(s_buf).await?;
        if read == 0 {
            break;
        }
        let actual_data = &s_buf[0..read];
        total_read += read;
        if total_read > max_read {
            bail!("Request too large {total_read} > {max_read}");
        }
        data_store.push(actual_data.to_owned());
    }
    let final_buffer = data_store.concat();
    Ok(final_buffer)
}

#[embassy_executor::task]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
pub async fn http_server(reboot_now: Arc<AtomicBool>, stack: Stack<'static>) {
    let buffer: TcpBuffers<2, 1024, 1024> = TcpBuffers::new();
    let tcp = Tcp::new(stack, &buffer);
    let acceptor = tcp
        .bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 80))
        .await
        .unwrap();

    let mut server: Server<2, 512, 15> = Server::new();
    server
        .run(Some(5000), acceptor, HTTPRequestRouter { reboot_now })
        .await
        .expect("Tcp stack error");
    info!("Webserver started and waiting for connections");

    //TODO https if mbed_esp lands
}

async fn handle_json<'a, T, const N: usize>(
    conn: &mut Connection<'a, T, N>,
    chain: FatResult<Option<String>>,
) -> FatResult<u32>
where
    T: Read + Write,
    <T as edge_nal::io::ErrorType>::Error: Debug,
{
    match chain {
        Ok(answer) => match answer {
            Some(json) => {
                conn.initiate_response(
                    200,
                    Some("OK"),
                    &[
                        ("Access-Control-Allow-Origin", "*"),
                        ("Access-Control-Allow-Headers", "*"),
                        ("Access-Control-Allow-Methods", "*"),
                        ("Content-Type", "application/json"),
                    ],
                )
                .await?;
                conn.write_all(json.as_bytes()).await?;
                Ok(200)
            }
            None => {
                conn.initiate_response(
                    200,
                    Some("OK"),
                    &[
                        ("Access-Control-Allow-Origin", "*"),
                        ("Access-Control-Allow-Headers", "*"),
                        ("Access-Control-Allow-Methods", "*"),
                    ],
                )
                .await?;
                Ok(200)
            }
        },
        Err(err) => {
            let error_text = err.to_string();
            info!("error handling process {error_text}");

            conn.initiate_response(
                500,
                Some("OK"),
                &[
                    ("Access-Control-Allow-Origin", "*"),
                    ("Access-Control-Allow-Headers", "*"),
                    ("Access-Control-Allow-Methods", "*"),
                ],
            )
            .await?;
            conn.write_all(error_text.as_bytes()).await?;
            Ok(500)
        }
    }
}
