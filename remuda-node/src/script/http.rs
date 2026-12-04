//! Lua options and callbacks for the HTTP APIs.

use crate::connection::http::{validate_pin_only, HttpRequest};
use crate::script::image::Image;
use std::time::Duration;

fn tls_options(
    options: &mlua::Table,
    api: &str,
) -> mlua::Result<(Option<String>, Option<String>, bool)> {
    let ca_file = options.get::<Option<String>>("ca_file")?;
    let pin = options.get::<Option<String>>("pin")?;
    let pin_only = match options.get::<mlua::Value>("pin_only")? {
        mlua::Value::Nil => false,
        mlua::Value::Boolean(value) => value,
        _ => {
            return Err(mlua::Error::runtime(format!(
                "{api} pin_only must be a boolean.\nNext: set pin_only to true or false"
            )));
        }
    };
    validate_pin_only(pin_only, pin.as_deref(), api).map_err(mlua::Error::runtime)?;
    Ok((ca_file, pin, pin_only))
}

pub(super) fn install(lua: &mlua::Lua, remuda: &mlua::Table, image: Image) -> mlua::Result<()> {
    let http = lua.create_table()?;
    let request_image = image.clone();
    http.set(
        "request",
        lua.create_function(move |lua, options: mlua::Table| {
            let method: String = options.get("method")?;
            let url: String = options.get("url")?;
            let timeout = duration_option(&options, "timeout", None, "http.request")?
                .ok_or_else(|| mlua::Error::runtime("http.request requires timeout"))?;
            let connect_timeout = duration_option(
                &options,
                "connect_timeout",
                Some(timeout.min(Duration::from_secs(10))),
                "http.request",
            )?
            .unwrap();
            let max_bytes = options
                .get::<Option<usize>>("max_bytes")?
                .unwrap_or(1024 * 1024);
            let body = options
                .get::<Option<mlua::LuaString>>("body")?
                .map(|value| value.as_bytes().to_vec())
                .unwrap_or_default();
            let (ca_file, pin, pin_only) = tls_options(&options, "http.request")?;
            let callback: mlua::Function = options.get("callback")?;
            let mut headers = Vec::new();
            if let Some(table) = options.get::<Option<mlua::Table>>("headers")? {
                for pair in table.pairs::<String, mlua::LuaString>() {
                    let (name, value) = pair?;
                    headers.push((name, value.as_bytes().to_vec()));
                }
            }
            let task = request_image.start_http(HttpRequest {
                method,
                url,
                headers,
                body,
                timeout,
                connect_timeout,
                max_bytes,
                ca_file,
                pin,
                pin_only,
            });
            let key = format!("remuda.http.callback.{}", task.id);
            lua.set_named_registry_value(&key, callback)?;
            let handle = lua.create_table()?;
            handle.set(
                "cancel",
                lua.create_function(move |_, _: mlua::MultiValue| {
                    task.cancel();
                    Ok(())
                })?,
            )?;
            Ok(handle)
        })?,
    )?;
    let peer_image = image.clone();
    http.set(
        "peer_certificate",
        lua.create_function(move |lua, options: mlua::Table| {
            let url: String = options.get("url")?;
            let timeout = duration_option(&options, "timeout", None, "http.peer_certificate")?
                .ok_or_else(|| mlua::Error::runtime("http.peer_certificate requires timeout"))?;
            let connect_timeout = duration_option(
                &options,
                "connect_timeout",
                Some(timeout.min(Duration::from_secs(10))),
                "http.peer_certificate",
            )?
            .unwrap();
            let (ca_file, pin, pin_only) = tls_options(&options, "http.peer_certificate")?;
            let callback: mlua::Function = options.get("callback")?;
            let task = peer_image.start_peer_certificate(HttpRequest {
                method: "GET".into(),
                url,
                headers: Vec::new(),
                body: Vec::new(),
                timeout,
                connect_timeout,
                max_bytes: 0,
                ca_file,
                pin,
                pin_only,
            });
            let key = format!("remuda.http.callback.{}", task.id);
            lua.set_named_registry_value(&key, callback)?;
            let handle = lua.create_table()?;
            handle.set(
                "cancel",
                lua.create_function(move |_, _: mlua::MultiValue| {
                    task.cancel();
                    Ok(())
                })?,
            )?;
            Ok(handle)
        })?,
    )?;
    remuda.set("http", http)
}

fn duration_option(
    options: &mlua::Table,
    name: &str,
    default: Option<Duration>,
    api: &str,
) -> mlua::Result<Option<Duration>> {
    let seconds = options.get::<Option<f64>>(name)?;
    let Some(seconds) = seconds else {
        return Ok(default);
    };
    if !seconds.is_finite() || seconds <= 0.0 || seconds > 3600.0 {
        return Err(mlua::Error::runtime(format!(
            "{api} {name} must be between 0 and 3600 seconds"
        )));
    }
    Ok(Some(Duration::from_secs_f64(seconds)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn invalid_timeout_error_names_peer_certificate_api() {
        let lua = mlua::Lua::new();
        let options = lua.create_table().unwrap();
        options.set("timeout", 3601.0).unwrap();
        let error = super::duration_option(&options, "timeout", None, "http.peer_certificate")
            .unwrap_err()
            .to_string();
        assert!(error.contains("http.peer_certificate timeout"), "{error}");
        let request_error = super::duration_option(&options, "timeout", None, "http.request")
            .unwrap_err()
            .to_string();
        assert!(
            request_error.contains("http.request timeout"),
            "{request_error}"
        );
    }
}
