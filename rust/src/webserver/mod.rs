//offer ota and config mode

use crate::config::PlantControllerConfig;
use crate::hal::{esp_set_time, esp_time};
use crate::log::LOG_ACCESS;
use crate::tank::{determine_tank_state, TankInfo};
use crate::FatError::{FatError, FatResult};
use crate::{bail, get_version, log::LogMessage, BOARD_ACCESS};
use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use chrono::DateTime;
use core::fmt::{Debug, Display};
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::result::Result::Ok;
use core::str::from_utf8;
use core::sync::atomic::{AtomicBool, Ordering};
use edge_http::io::server::{Connection, Handler, Server};
use edge_http::Method;
use edge_nal::TcpBind;
use edge_nal_embassy::{Tcp, TcpBuffers};
use embassy_net::Stack;
use embassy_time::Instant;
use embedded_io_async::{Read, Write};
use esp_println::println;
use log::info;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Debug)]
struct SSIDList {
    ssids: Vec<String>,
}

#[derive(Serialize, Debug)]
struct LoadData<'a> {
    rtc: &'a str,
    native: &'a str,
}

#[derive(Serialize, Debug)]
struct Moistures {
    moisture_a: Vec<String>,
    moisture_b: Vec<String>,
}

#[derive(Serialize, Debug)]
struct SolarState {
    mppt_voltage: f32,
    mppt_current: f32,
    is_day: bool,
}

#[derive(Deserialize, Debug)]
struct SetTime<'a> {
    time: &'a str,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TestPump {
    pump: usize,
}

#[derive(Serialize, Deserialize, PartialEq, Debug)]
pub struct WebBackupHeader {
    timestamp: String,
    size: u16,
}

#[derive(Deserialize)]
pub struct NightLampCommand {
    active: bool,
}
//
//

//
// fn get_timezones(
//     _request: &mut Request<&mut EspHttpConnection>,
// ) -> Result<Option<std::string::String>, anyhow::Error> {
//     // Get all timezones using chrono-tz
//     let timezones: Vec<&'static str> = chrono_tz::TZ_VARIANTS.iter().map(|tz| tz.name()).collect();
//
//     // Convert to JSON
//     let json = serde_json::to_string(&timezones)?;
//     anyhow::Ok(Some(json))
// }
//
// fn get_live_moisture(
//     _request: &mut Request<&mut EspHttpConnection>,
// ) -> Result<Option<std::string::String>, anyhow::Error> {
//     let mut board = BOARD_ACCESS.lock().expect("Should never fail");
//     let plant_state =
//         Vec::from_iter((0..PLANT_COUNT).map(|i| PlantState::read_hardware_state(i, &mut board)));
//     let a = Vec::from_iter(plant_state.iter().map(|s| match &s.sensor_a {
//         MoistureSensorState::Disabled => "disabled".to_string(),
//         MoistureSensorState::MoistureValue {
//             raw_hz,
//             moisture_percent,
//         } => {
//             format!("{moisture_percent:.2}% {raw_hz}hz",)
//         }
//         MoistureSensorState::SensorError(err) => format!("{err:?}"),
//     }));
//     let b = Vec::from_iter(plant_state.iter().map(|s| match &s.sensor_b {
//         MoistureSensorState::Disabled => "disabled".to_string(),
//         MoistureSensorState::MoistureValue {
//             raw_hz,
//             moisture_percent,
//         } => {
//             format!("{moisture_percent:.2}% {raw_hz}hz",)
//         }
//         MoistureSensorState::SensorError(err) => format!("{err:?}"),
//     }));
//
//     let data = Moistures {
//         moisture_a: a,
//         moisture_b: b,
//     };
//     let json = serde_json::to_string(&data)?;
//
//     anyhow::Ok(Some(json))
// }
//
//
// fn backup_config(
//     request: &mut Request<&mut EspHttpConnection>,
// ) -> Result<Option<std::string::String>, anyhow::Error> {
//     let all = read_up_to_bytes_from_request(request, Some(3072))?;
//     let mut board = BOARD_ACCESS.lock().expect("board access");
//
//     //TODO how to handle progress here? prior versions animated the fault leds while running
//     board.board_hal.get_rtc_module().backup_config(&all)?;
//     anyhow::Ok(Some("saved".to_owned()))
// }
//
// fn get_backup_config(
//     _request: &mut Request<&mut EspHttpConnection>,
// ) -> Result<Option<std::string::String>, anyhow::Error> {
//     let mut board = BOARD_ACCESS.lock().expect("board access");
//     let json = match board.board_hal.get_rtc_module().get_backup_config() {
//         Ok(config) => from_utf8(&config)?.to_owned(),
//         Err(err) => {
//             log::info!("Error get backup config {:?}", err);
//             err.to_string()
//         }
//     };
//     anyhow::Ok(Some(json))
// }
//
// fn backup_info(
//     _request: &mut Request<&mut EspHttpConnection>,
// ) -> Result<Option<std::string::String>, anyhow::Error> {
//     let mut board = BOARD_ACCESS.lock().expect("Should never fail");
//     let header = board.board_hal.get_rtc_module().get_backup_info();
//     let json = match header {
//         Ok(h) => {
//             let timestamp = DateTime::from_timestamp_millis(h.timestamp).unwrap();
//             let wbh = WebBackupHeader {
//                 timestamp: timestamp.to_rfc3339(),
//                 size: h.size,
//             };
//             serde_json::to_string(&wbh)?
//         }
//         Err(err) => {
//             let wbh = WebBackupHeader {
//                 timestamp: err.to_string(),
//                 size: 0,
//             };
//             serde_json::to_string(&wbh)?
//         }
//     };
//     anyhow::Ok(Some(json))
// }
//

//

//
// fn pump_test(
//     request: &mut Request<&mut EspHttpConnection>,
// ) -> Result<Option<std::string::String>, anyhow::Error> {
//     let actual_data = read_up_to_bytes_from_request(request, None)?;
//     let pump_test: TestPump = serde_json::from_slice(&actual_data)?;
//     let mut board = BOARD_ACCESS.lock().unwrap();
//
//     let config = &board.board_hal.get_config().plants[pump_test.pump].clone();
//     let pump_result = do_secure_pump(&mut board, pump_test.pump, config, false)?;
//     board.board_hal.pump(pump_test.pump, false)?;
//     anyhow::Ok(Some(serde_json::to_string(&pump_result)?))
// }
//
//
// fn night_lamp_test(
//     request: &mut Request<&mut EspHttpConnection>,
// ) -> Result<Option<std::string::String>, anyhow::Error> {
//     let actual_data = read_up_to_bytes_from_request(request, None)?;
//     let light_command: NightLampCommand = serde_json::from_slice(&actual_data)?;
//     let mut board = BOARD_ACCESS.lock().unwrap();
//     board.board_hal.light(light_command.active)?;
//     anyhow::Ok(None)
// }
//
// fn wifi_scan(
//     _request: &mut Request<&mut EspHttpConnection>,
// ) -> Result<Option<std::string::String>, anyhow::Error> {
//     let mut board = BOARD_ACCESS.lock().unwrap();
//     let scan_result = board.board_hal.get_esp().wifi_scan()?;
//     let mut ssids: Vec<&String<32>> = Vec::new();
//     scan_result.iter().for_each(|s| ssids.push(&s.ssid));
//     let ssid_json = serde_json::to_string(&SSIDList { ssids })?;
//     log::info!("Sending ssid list {}", &ssid_json);
//     anyhow::Ok(Some(ssid_json))
// }
//

//
// fn ota(
//     request: &mut Request<&mut EspHttpConnection>,
// ) -> Result<Option<std::string::String>, anyhow::Error> {
//     let mut board = BOARD_ACCESS.lock().unwrap();
//     let mut ota = OtaUpdate::begin()?;
//     log::info!("start ota");
//
//     //having a larger buffer is not really faster, requires more stack and prevents the progress bar from working ;)
//     const BUFFER_SIZE: usize = 512;
//     let mut buffer: [u8; BUFFER_SIZE] = [0; BUFFER_SIZE];
//     let mut total_read: usize = 0;
//     let mut lastiter = 0;
//     loop {
//         let read = request.read(&mut buffer)?;
//         total_read += read;
//         let to_write = &buffer[0..read];
//         //delay for watchdog and wifi stuff
//         board.board_hal.get_esp().delay.delay_ms(1);
//
//         let iter = (total_read / 1024) % 8;
//         if iter != lastiter {
//             board.board_hal.general_fault(iter % 5 == 0);
//             for i in 0..PLANT_COUNT {
//                 let _ = board.board_hal.fault(i, iter == i);
//             }
//             lastiter = iter;
//         }
//
//         ota.write(to_write)?;
//         if read == 0 {
//             break;
//         }
//     }
//     log::info!("wrote bytes ota {total_read}");
//     log::info!("finish ota");
//     let partition = ota.raw_partition();
//     log::info!("finalizing and changing boot partition to {partition:?}");
//
//     let mut finalizer = ota.finalize()?;
//     log::info!("changing boot partition");
//     board.board_hal.get_esp().set_restart_to_conf(true);
//     drop(board);
//     finalizer.set_as_boot_partition()?;
//     anyhow::Ok(None)
// }
//

struct HttpHandler {
    reboot_now: Arc<AtomicBool>,
}

impl Handler for HttpHandler {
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

        let prefix = "/file?filename=";
        let status = if path.starts_with(prefix) {
            let filename = &path[prefix.len()..];
            info!("file request for {} with method {}", filename, method);
            match method {
                Method::Delete => {
                    let mut board = BOARD_ACCESS.get().await.lock().await;
                    board
                        .board_hal
                        .get_esp()
                        .delete_file(filename.to_owned())
                        .await?;
                    Some(200)
                }
                Method::Get => {
                    let disp = format!("attachment; filename=\"{filename}\"");
                    let size = {
                        let mut board = BOARD_ACCESS.get().await.lock().await;
                        board
                            .board_hal
                            .get_esp()
                            .get_size(filename.to_owned())
                            .await?
                    };

                    conn.initiate_response(
                        200,
                        Some("OK"),
                        &[
                            ("Content-Type", "application/octet-stream"),
                            ("Content-Disposition", disp.as_str()),
                            ("Content-Length", &format!("{}", size)),
                        ],
                    )
                    .await?;

                    let mut chunk = 0;
                    loop {
                        let mut board = BOARD_ACCESS.get().await.lock().await;
                        let read_chunk = board
                            .board_hal
                            .get_esp()
                            .get_file(filename.to_owned(), chunk)
                            .await?;
                        let length = read_chunk.1;
                        if length == 0 {
                            info!("file request for {} finished", filename);
                            break;
                        }
                        let data = &read_chunk.0[0..length];
                        conn.write_all(data).await?;
                        if length < read_chunk.0.len() {
                            info!("file request for {} finished", filename);
                            break;
                        }
                        chunk = chunk + 1;
                    }
                    Some(200)
                }
                Method::Post => {
                    {
                        let mut board = BOARD_ACCESS.get().await.lock().await;
                        //ensure file is deleted, otherwise we would need to truncate the file which will not work with streaming
                        let _ = board
                            .board_hal
                            .get_esp()
                            .delete_file(filename.to_owned())
                            .await;
                    }

                    let mut offset = 0_usize;
                    loop {
                        let mut buf = [0_u8; 1024];
                        let to_write = conn.read(&mut buf).await?;
                        if to_write == 0 {
                            info!("file request for {} finished", filename);
                            break;
                        } else {
                            let mut board = BOARD_ACCESS.get().await.lock().await;
                            board
                                .board_hal
                                .get_esp()
                                .write_file(filename.to_owned(), offset as u32, &buf[0..to_write])
                                .await?;
                        }
                        offset = offset + to_write
                    }

                    Some(200)
                }
                _ => None,
            }
        } else {
            match method {
                Method::Get => match path {
                    "/favicon.ico" => {
                        conn.initiate_response(
                            200,
                            Some("OK"),
                            &[("Content-Type", "image/x-icon")],
                        )
                        .await?;
                        conn.write_all(include_bytes!("favicon.ico")).await?;
                        Some(200)
                    }
                    "/" => {
                        conn.initiate_response(
                            200,
                            Some("OK"),
                            &[("Content-Type", "text/html"), ("Content-Encoding", "gzip")],
                        )
                        .await?;
                        conn.write_all(include_bytes!("index.html.gz")).await?;
                        Some(200)
                    }
                    "/bundle.js" => {
                        conn.initiate_response(
                            200,
                            Some("OK"),
                            &[
                                ("Content-Type", "text/javascript"),
                                ("Content-Encoding", "gzip"),
                            ],
                        )
                        .await?;
                        conn.write_all(include_bytes!("bundle.js.gz")).await?;
                        Some(200)
                    }
                    "/log" => {
                        let buf = get_log(conn).await;
                        Some(200)
                    }
                    &_ => {
                        let json = match path {
                            "/version" => Some(get_version_web(conn).await),
                            "/time" => Some(get_time(conn).await),
                            "/battery" => Some(get_battery_state(conn).await),
                            "/solar" => Some(get_solar_state(conn).await),
                            "/get_config" => Some(get_config(conn).await),
                            "/files" => Some(list_files(conn).await),
                            "/log_localization" => Some(get_log_localization_config(conn).await),
                            "/wifiscan" => Some(wifi_scan(conn).await),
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
                        "/reboot" => {
                            let mut board = BOARD_ACCESS.get().await.lock().await;
                            board.board_hal.get_esp().set_restart_to_conf(true);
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
                Method::Options | Method::Delete | Method::Head | Method::Put => None,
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

//     .fn_handler("/file", Method::Get, move |request| {
//         let filename = query_param(request.uri(), "filename").unwrap();
//         let file_handle = BOARD_ACCESS
//             .lock()
//             .unwrap()
//             .board_hal
//             .get_esp()
//             .get_file_handle(&filename, false);
//         match file_handle {
//             Ok(mut file_handle) => {
//                 let headers = [("Access-Control-Allow-Origin", "*")];
//                 let mut response = request.into_response(200, None, &headers)?;
//                 const BUFFER_SIZE: usize = 512;
//                 let mut buffer: [u8; BUFFER_SIZE] = [0; BUFFER_SIZE];
//                 let mut total_read: usize = 0;
//                 loop {
//                     unsafe { vTaskDelay(1) };
//                     let read = std::io::Read::read(&mut file_handle, &mut buffer)?;
//                     total_read += read;
//                     let to_write = &buffer[0..read];
//                     response.write(to_write)?;
//                     if read == 0 {
//                         break;
//                     }
//                 }
//                 log::info!("wrote {total_read} for file {filename}");
//                 drop(file_handle);
//                 response.flush()?;
//             }
//             Err(err) => {
//                 //todo set headers here for filename to be error
//                 let error_text = err.to_string();
//                 log::info!("error handling get file {}", error_text);
//                 cors_response(request, 500, &error_text)?;
//             }
//         }
//         anyhow::Ok(())
//     })
//     .unwrap();
// server
//     .fn_handler("/file", Method::Post, move |mut request| {
//         let filename = query_param(request.uri(), "filename").unwrap();
//         let mut board = BOARD_ACCESS.lock().unwrap();
//         let file_handle = board.board_hal.get_esp().get_file_handle(&filename, true);
//         match file_handle {
//             //TODO get free filesystem size, check against during write if not to large
//             Ok(mut file_handle) => {
//                 const BUFFER_SIZE: usize = 512;
//                 let mut buffer: [u8; BUFFER_SIZE] = [0; BUFFER_SIZE];
//                 let mut total_read: usize = 0;
//                 let mut lastiter = 0;
//                 loop {
//                     let iter = (total_read / 1024) % 8;
//                     if iter != lastiter {
//                         for i in 0..PLANT_COUNT {
//                             let _ = board.board_hal.fault(i, iter == i);
//                         }
//                         lastiter = iter;
//                     }
//
//                     let read = request.read(&mut buffer)?;
//                     total_read += read;
//                     let to_write = &buffer[0..read];
//                     std::io::Write::write(&mut file_handle, to_write)?;
//                     if read == 0 {
//                         break;
//                     }
//                 }
//                 cors_response(request, 200, &format!("saved {total_read} bytes"))?;
//             }
//             Err(err) => {
//                 //todo set headers here for filename to be error
//                 let error_text = err.to_string();
//                 log::info!("error handling get file {}", error_text);
//                 cors_response(request, 500, &error_text)?;
//             }
//         }
//         drop(board);
//         anyhow::Ok(())
//     })
//     .unwrap();

async fn tank_info<T, const N: usize>(
    request: &mut Connection<'_, T, N>,
) -> Result<Option<String>, FatError>
where
    T: Read + Write,
{
    let mut board = BOARD_ACCESS.get().await.lock().await;
    determine_tank_state(&mut board);
    //should be multsampled
    let sensor = board.board_hal.get_tank_sensor()?;

    let water_temp = sensor.water_temperature_c().await?;
    Ok(Some(serde_json::to_string(&tank_info.as_mqtt_info(
        &board.board_hal.get_config().tank,
        &water_temp,
    ))?))
}

async fn write_time<T, const N: usize>(
    request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>>
where
    T: Read + Write,
{
    let actual_data = read_up_to_bytes_from_request(request, None).await?;
    let time: SetTime = serde_json::from_slice(&actual_data)?;
    let parsed = DateTime::parse_from_rfc3339(time.time).unwrap();
    esp_set_time(parsed).await;
    Ok(None)
}

async fn set_config<T, const N: usize>(
    request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>>
where
    T: Read + Write,
{
    let all = read_up_to_bytes_from_request(request, Some(4096)).await?;
    let length = all.len();
    let config: PlantControllerConfig = serde_json::from_slice(&all)?;

    let mut board = BOARD_ACCESS.get().await.lock().await;
    board.board_hal.get_esp().save_config(all).await?;
    log::info!("Wrote config config {:?} with size {}", config, length);
    board.board_hal.set_config(config);
    Ok(Some("saved".to_string()))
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
        let mut buf = [0_u8; 64];
        let read = request.read(&mut buf).await?;
        if read == 0 {
            break;
        }
        let actual_data = &buf[0..read];
        total_read += read;
        if total_read > max_read {
            bail!("Request too large {total_read} > {max_read}");
        }
        data_store.push(actual_data.to_owned());
    }
    let allvec = data_store.concat();
    log::info!("Raw data {}", from_utf8(&allvec)?);
    Ok(allvec)
}

async fn wifi_scan<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    info!("start wifi scan");
    //let scan_result = board.board_hal.get_esp().wifi_scan().await?
    //FIXME currently panics
    let mut ssids: Vec<String> = Vec::new();
    //scan_result
    //.iter()
    //.for_each(|s| ssids.push(s.ssid.to_string()));
    let ssid_json = serde_json::to_string(&SSIDList { ssids })?;
    info!("Sending ssid list {}", &ssid_json);
    Ok(Some(ssid_json))
}

async fn get_log<T, const N: usize>(conn: &mut Connection<'_, T, N>) -> FatResult<()>
where
    T: Read + Write,
{
    let log = LOG_ACCESS.lock().await.get();
    conn.initiate_response(200, Some("OK"), &[("Content-Type", "text/javascript")])
        .await?;
    conn.write_all("[".as_bytes()).await?;
    let mut append = false;
    for entry in log {
        if append {
            conn.write_all(",".as_bytes()).await?;
        }
        append = true;
        let json = serde_json::to_string(&entry)?;
        conn.write_all(json.as_bytes()).await?;
    }
    conn.write_all("]".as_bytes()).await?;
    Ok(())
}

async fn get_log_localization_config<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    Ok(Some(serde_json::to_string(
        &LogMessage::to_log_localisation_config(),
    )?))
}
async fn list_files<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    let result = board.board_hal.get_esp().list_files().await?;
    let file_list_json = serde_json::to_string(&result)?;
    Ok(Some(file_list_json))
}
async fn get_config<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    let json = serde_json::to_string(&board.board_hal.get_config())?;
    Ok(Some(json))
}

async fn get_solar_state<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    let state = SolarState {
        mppt_voltage: board.board_hal.get_mptt_voltage().await?.as_millivolts() as f32,
        mppt_current: board.board_hal.get_mptt_current().await?.as_milliamperes() as f32,
        is_day: board.board_hal.is_day(),
    };
    Ok(Some(serde_json::to_string(&state)?))
}

async fn get_battery_state<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    let battery_state = board
        .board_hal
        .get_battery_monitor()
        .get_battery_state()
        .await?;
    Ok(Some(serde_json::to_string(&battery_state)?))
}

async fn get_version_web<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    Ok(Some(serde_json::to_string(&get_version(&mut board).await)?))
}

async fn get_time<T, const N: usize>(
    _request: &mut Connection<'_, T, N>,
) -> FatResult<Option<String>> {
    let mut board = BOARD_ACCESS.get().await.lock().await;
    //TODO do not fail if rtc module is missing
    let native = esp_time().await.to_rfc3339();
    let rtc = "todo";
    // board
    //     .board_hal
    //     .get_rtc_module()
    //     .get_rtc_time()
    //     .await?
    //     .to_rfc3339();

    let data = LoadData {
        rtc,
        native: native.as_str(),
    };
    let json = serde_json::to_string(&data)?;

    Ok(Some(json))
}

#[embassy_executor::task]
pub async fn httpd(reboot_now: Arc<AtomicBool>, stack: Stack<'static>) {
    let buffer: TcpBuffers<2, 1024, 1024> = TcpBuffers::new();
    let tcp = Tcp::new(stack, &buffer);
    let acceptor = tcp
        .bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)), 80))
        .await
        .unwrap();

    let mut server: Server<2, 512, 15> = Server::new();
    server
        .run(Some(5000), acceptor, HttpHandler { reboot_now })
        .await
        .expect("TODO: panic message");
    println!("Wait for connection...");

    // let server_config = Configuration {
    //     stack_size: 32768,
    //     ..Default::default()
    // };
    // let mut server: Box<EspHttpServer<'static>> =
    //     Box::new(EspHttpServer::new(&server_config).unwrap());
    // server
    //     .fn_handler("/version", Method::Get, |request| {
    //         handle_error_to500(request, get_version_web)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/log", Method::Get, |request| {
    //         handle_error_to500(request, get_log)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/log_localization", Method::Get, |request| {
    //         cors_response(request, 200, &get_log_localization_config().unwrap())
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/battery", Method::Get, |request| {
    //         handle_error_to500(request, get_battery_state)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/solar", Method::Get, |request| {
    //         handle_error_to500(request, get_solar_state)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/time", Method::Get, |request| {
    //         handle_error_to500(request, get_time)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/moisture", Method::Get, |request| {
    //         handle_error_to500(request, get_live_moisture)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/time", Method::Post, |request| {
    //         handle_error_to500(request, write_time)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/tank", Method::Get, |request| {
    //         handle_error_to500(request, tank_info)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/pumptest", Method::Post, |request| {
    //         handle_error_to500(request, pump_test)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/lamptest", Method::Post, |request| {
    //         handle_error_to500(request, night_lamp_test)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/boardtest", Method::Post, move |_| {
    //         BOARD_ACCESS.lock().unwrap().board_hal.test()
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/wifiscan", Method::Post, move |request| {
    //         handle_error_to500(request, wifi_scan)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/ota", Method::Post, |request| {
    //         handle_error_to500(request, ota)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/ota", Method::Options, |request| {
    //         cors_response(request, 200, "")
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/get_config", Method::Get, move |request| {
    //         handle_error_to500(request, get_config)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/get_backup_config", Method::Get, move |request| {
    //         handle_error_to500(request, get_backup_config)
    //     })
    //     .unwrap();
    //
    // server
    //     .fn_handler("/backup_config", Method::Post, move |request| {
    //         handle_error_to500(request, backup_config)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/backup_info", Method::Get, move |request| {
    //         handle_error_to500(request, backup_info)
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/files", Method::Get, move |request| {
    //         handle_error_to500(request, list_files)
    //     })
    //     .unwrap();
    // let reboot_now_for_reboot = reboot_now.clone();
    // server
    //     .fn_handler("/reboot", Method::Post, move |_| {
    //         BOARD_ACCESS
    //             .lock()
    //             .unwrap()
    //             .board_hal
    //             .get_esp()
    //             .set_restart_to_conf(true);
    //         reboot_now_for_reboot.store(true, std::sync::atomic::Ordering::Relaxed);
    //         anyhow::Ok(())
    //     })
    //     .unwrap();
    //
    // unsafe { vTaskDelay(1) };
    //
    // let reboot_now_for_exit = reboot_now.clone();
    // server
    //     .fn_handler("/exit", Method::Post, move |_| {
    //         reboot_now_for_exit.store(true, std::sync::atomic::Ordering::Relaxed);
    //         anyhow::Ok(())
    //     })
    //     .unwrap();
    // server

    //
    // server
    //     .fn_handler("/file", Method::Delete, move |request| {
    //         let filename = query_param(request.uri(), "filename").unwrap();
    //         let copy = filename.clone();
    //         let mut board = BOARD_ACCESS.lock().unwrap();
    //         match board.board_hal.get_esp().delete_file(&filename) {
    //             Ok(_) => {
    //                 let info = format!("Deleted file {copy}");
    //                 cors_response(request, 200, &info)?;
    //             }
    //             Err(err) => {
    //                 let info = format!("Could not delete file {copy} {err:?}");
    //                 cors_response(request, 400, &info)?;
    //             }
    //         }
    //         anyhow::Ok(())
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/file", Method::Options, |request| {
    //         cors_response(request, 200, "")
    //     })
    //     .unwrap();
    // unsafe { vTaskDelay(1) };
    // server
    //     .fn_handler("/", Method::Get, move |request| {
    //         let mut response = request.into_ok_response()?;
    //         response.write(include_bytes!("index.html"))?;
    //         anyhow::Ok(())
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/favicon.ico", Method::Get, |request| {
    //         request
    //             .into_ok_response()?
    //             .write(include_bytes!("favicon.ico"))?;
    //         anyhow::Ok(())
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/bundle.js", Method::Get, |request| {
    //         request
    //             .into_ok_response()?
    //             .write(include_bytes!("bundle.js"))?;
    //         anyhow::Ok(())
    //     })
    //     .unwrap();
    // server
    //     .fn_handler("/timezones", Method::Get, move |request| {
    //         handle_error_to500(request, get_timezones)
    //     })
    //     .unwrap();
    //server
}
//

async fn handle_json<'a, T, const N: usize>(
    conn: &mut Connection<'a, T, N>,
    chain: FatResult<Option<String>>,
) -> FatResult<u32>
where
    T: Read + Write,
    <T as embedded_io_async::ErrorType>::Error: Debug,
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
            info!("error handling process {}", error_text);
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
