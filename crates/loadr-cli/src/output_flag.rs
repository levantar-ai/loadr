//! Parsing for `--output kind=value` flags.

use loadr_config::OutputConfig;

/// Parse `json=path`, `csv=path`, `prometheus=listen_addr`,
/// `influxdb=url,database`, `statsd=addr`, `otlp=endpoint`.
pub fn parse_output_flag(spec: &str) -> Result<OutputConfig, String> {
    let (kind, value) = spec
        .split_once('=')
        .ok_or_else(|| format!("invalid --output `{spec}`; expected kind=value"))?;
    match kind {
        "json" => Ok(OutputConfig::Json { path: value.into() }),
        "csv" => Ok(OutputConfig::Csv { path: value.into() }),
        "prometheus" => Ok(OutputConfig::Prometheus {
            listen: Some(value.to_string()),
            remote_write_url: None,
            interval: None,
        }),
        "influxdb" => {
            let (url, database) = value
                .split_once(',')
                .ok_or_else(|| "influxdb output needs url,database".to_string())?;
            Ok(OutputConfig::Influxdb {
                url: url.to_string(),
                database: database.to_string(),
                token: None,
                organization: None,
                interval: None,
            })
        }
        "statsd" => Ok(OutputConfig::Statsd {
            address: value.to_string(),
            prefix: None,
        }),
        "otlp" => Ok(OutputConfig::Otlp {
            endpoint: value.to_string(),
            protocol: Default::default(),
            headers: Default::default(),
            interval: None,
        }),
        other => Err(format!(
            "unknown output kind `{other}` (json, csv, prometheus, influxdb, statsd, otlp)"
        )),
    }
}

type Traces = (
    loadr_outputs::TracesOutput,
    tokio::sync::mpsc::Sender<loadr_core::output::IterationSpan>,
);

/// Parse `otlp`, `otlp=URL` and `otlp=URL,proto=http,header.NAME=VALUE`; `none` is none.
pub fn parse_traces_flag(spec: &str) -> Result<Option<Traces>, String> {
    use loadr_config::OtlpProtocol;
    let mut parts = spec.split(',');
    let first = parts.next().unwrap_or_default();
    let (kind, endpoint) = first.split_once('=').unwrap_or((first, ""));
    match kind {
        "none" => return Ok(None),
        "otlp" | "otel" => {}
        _ => {
            return Err(format!(
                "invalid --traces-output `{kind}`: use otlp or none"
            ))
        }
    }
    let mut protocol = OtlpProtocol::Grpc;
    let mut headers = indexmap::IndexMap::new();
    for part in parts {
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        match (name, value) {
            ("proto", "grpc") => protocol = OtlpProtocol::Grpc,
            ("proto", "http") => protocol = OtlpProtocol::Http,
            _ => match name.strip_prefix("header.") {
                Some(name) if !name.is_empty() => {
                    headers.insert(name.to_string(), value.to_string());
                }
                // Without its value, which may be a secret.
                _ => return Err(format!("invalid --traces-output: `{name}`")),
            },
        }
    }
    let endpoint = match (endpoint, protocol) {
        ("", OtlpProtocol::Grpc) => "http://127.0.0.1:4317",
        ("", OtlpProtocol::Http) => "http://127.0.0.1:4318",
        (given, _) => given,
    };
    let traces = loadr_outputs::TracesOutput::new(endpoint.to_string(), protocol, headers);
    Ok(Some(traces))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_traces() {
        let parsed = |spec| parse_traces_flag(spec).map(|traces| traces.is_some());
        assert_eq!(parsed("none"), Ok(false));
        for good in [
            "otlp",
            "otlp=http://a.test:1",
            "otel=a.test:1,proto=http,header.a=b=c",
        ] {
            assert_eq!(parsed(good), Ok(true), "{good}");
        }
        for bad in ["zipkin", "otlp,proto=x", "otlp,header.=a", "otlp,token=a"] {
            assert!(parsed(bad).is_err_and(|e| !e.contains("=a")), "{bad}");
        }
    }

    #[test]
    fn parses_kinds() {
        assert!(matches!(
            parse_output_flag("json=a.jsonl").unwrap(),
            OutputConfig::Json { .. }
        ));
        assert!(matches!(
            parse_output_flag("prometheus=127.0.0.1:9091").unwrap(),
            OutputConfig::Prometheus { .. }
        ));
        assert!(matches!(
            parse_output_flag("influxdb=http://x:8086,db").unwrap(),
            OutputConfig::Influxdb { .. }
        ));
        assert!(parse_output_flag("nope=1").is_err());
        assert!(parse_output_flag("json").is_err());
    }
}
