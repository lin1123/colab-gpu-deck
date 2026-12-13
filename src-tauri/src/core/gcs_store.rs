use chrono::Utc;
use hmac::{Hmac, Mac};
use quick_xml::events::Event;
use quick_xml::Reader;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use thiserror::Error;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Error)]
pub enum GcsError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("GCS configuration invalid: {0}")]
    InvalidConfig(String),
    #[error("GCS XML API error (HTTP {0}): {1}")]
    Api(u16, String),
    #[error("XML parse error: {0}")]
    Xml(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GcsBucketStats {
    pub bucket: String,
    pub cached_count: u32,
    pub total_size_gb: f64,
    pub object_count: usize,
}

pub fn normalize_bucket_name(raw: &str) -> String {
    raw.trim()
        .trim_start_matches("gs://")
        .trim_matches('/')
        .to_string()
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key size");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

pub struct SigV4Params<'a> {
    pub access_key: &'a str,
    pub secret_key: &'a str,
    pub region: &'a str,
    pub host: &'a str,
    pub canonical_uri: &'a str,
    pub canonical_query: &'a str,
    pub amz_date: &'a str,
    pub date_stamp: &'a str,
}

/// Computes an AWS S3 Signature Version 4 Authorization header for GCS XML API HMAC keys.
pub fn sign_s3_v4_get(params: &SigV4Params<'_>) -> String {
    let payload_hash = sha256_hex(b"");
    let canonical_headers = format!(
        "host:{}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{}\n",
        params.host, params.amz_date
    );
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical_request = format!(
        "GET\n{}\n{}\n{canonical_headers}\n{signed_headers}\n{payload_hash}",
        params.canonical_uri, params.canonical_query
    );

    let credential_scope = format!("{}/{}/s3/aws4_request", params.date_stamp, params.region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{credential_scope}\n{}",
        params.amz_date,
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(
        format!("AWS4{}", params.secret_key).as_bytes(),
        params.date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, params.region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    format!(
        "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
        params.access_key
    )
}

pub fn parse_list_objects_xml(bucket: &str, xml: &str) -> Result<GcsBucketStats, GcsError> {
    let mut reader = Reader::from_str(xml);
    let mut in_key = false;
    let mut in_size = false;
    let mut model_dirs: HashSet<String> = HashSet::new();
    let mut total_bytes: u64 = 0;
    let mut object_count: usize = 0;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                b"Key" => in_key = true,
                b"Size" => in_size = true,
                _ => {}
            },
            Ok(Event::End(e)) => match e.name().as_ref() {
                b"Key" => in_key = false,
                b"Size" => in_size = false,
                _ => {}
            },
            Ok(Event::Text(e)) => {
                let text = e
                    .unescape()
                    .map_err(|err| GcsError::Xml(err.to_string()))?
                    .into_owned();
                if in_key {
                    object_count += 1;
                    // Group cached models by top-level directory or model key
                    let trimmed = text.trim_matches('/');
                    if !trimmed.is_empty() {
                        let first = trimmed.split('/').next().unwrap_or(trimmed);
                        if !first.starts_with('.') {
                            model_dirs.insert(first.to_string());
                        }
                    }
                } else if in_size {
                    if let Ok(sz) = text.trim().parse::<u64>() {
                        total_bytes = total_bytes.saturating_add(sz);
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(GcsError::Xml(e.to_string())),
            _ => {}
        }
    }

    let total_size_gb = ((total_bytes as f64 / 1_073_741_824.0) * 10.0).round() / 10.0;
    Ok(GcsBucketStats {
        bucket: format!("gs://{}", normalize_bucket_name(bucket)),
        cached_count: model_dirs.len() as u32,
        total_size_gb,
        object_count,
    })
}

pub async fn fetch_bucket_stats(
    client: &Client,
    endpoint: &str,
    bucket_raw: &str,
    region: &str,
    access_key: &str,
    secret_key: &str,
) -> Result<GcsBucketStats, GcsError> {
    let bucket = normalize_bucket_name(bucket_raw);
    if bucket.is_empty() {
        return Err(GcsError::InvalidConfig("GCS 仓库桶名称不能为空".to_string()));
    }
    if access_key.trim().is_empty() || secret_key.trim().is_empty() {
        return Err(GcsError::InvalidConfig(
            "未配置 GCS HMAC Access Key / Secret Key".to_string(),
        ));
    }

    let endpoint_clean = endpoint.trim_end_matches('/');
    let parsed_ep = url::Url::parse(endpoint_clean)
        .map_err(|e| GcsError::InvalidConfig(e.to_string()))?;
    let host = parsed_ep
        .host_str()
        .ok_or_else(|| GcsError::InvalidConfig("无效的 GCS Endpoint".to_string()))?;

    let now = Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let canonical_uri = format!("/{bucket}");
    let canonical_query = "list-type=2";
    let payload_hash = sha256_hex(b"");

    let region_eff = if region.trim().is_empty() {
        "auto"
    } else {
        region.trim()
    };

    let auth = sign_s3_v4_get(&SigV4Params {
        access_key: access_key.trim(),
        secret_key: secret_key.trim(),
        region: region_eff,
        host,
        canonical_uri: &canonical_uri,
        canonical_query,
        amz_date: &amz_date,
        date_stamp: &date_stamp,
    });

    let full_url = format!("{endpoint_clean}{canonical_uri}?{canonical_query}");
    let resp = client
        .get(&full_url)
        .header("Host", host)
        .header("x-amz-date", &amz_date)
        .header("x-amz-content-sha256", &payload_hash)
        .header("Authorization", auth)
        .send()
        .await?;

    let status = resp.status().as_u16();
    let body = resp.text().await?;
    if status != 200 {
        return Err(GcsError::Api(status, body));
    }
    parse_list_objects_xml(&bucket, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gcs_list_objects_xml() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <ListBucketResult xmlns="http://doc.s3.amazonaws.com/2006-03-01">
          <Name>colab-models-4d6feb0d</Name>
          <Contents>
            <Key>qwen4-35b-a3b-uncensored/Qwen4-35B.Q8_0.gguf</Key>
            <Size>53687091200</Size>
          </Contents>
          <Contents>
            <Key>qwen4-35b-a3b-uncensored/mmproj-f16.gguf</Key>
            <Size>858993459</Size>
          </Contents>
          <Contents>
            <Key>minimax-h3/weights.safetensors</Key>
            <Size>10737418240</Size>
          </Contents>
        </ListBucketResult>"#;

        let stats = parse_list_objects_xml("gs://colab-models-4d6feb0d", xml).expect("parse");
        assert_eq!(stats.bucket, "gs://colab-models-4d6feb0d");
        assert_eq!(stats.cached_count, 2);
        assert_eq!(stats.object_count, 3);
        assert!((stats.total_size_gb - 60.8).abs() < 0.2);
    }

    #[test]
    fn produces_deterministic_sigv4_header() {
        let auth = sign_s3_v4_get(&SigV4Params {
            access_key: "GOOG1ETEST",
            secret_key: "secret123",
            region: "auto",
            host: "storage.googleapis.com",
            canonical_uri: "/colab-models-test",
            canonical_query: "list-type=2",
            amz_date: "20261213T050000Z",
            date_stamp: "20261213",
        });
        assert!(auth.starts_with(
            "AWS4-HMAC-SHA256 Credential=GOOG1ETEST/20261213/auto/s3/aws4_request"
        ));
        assert!(auth.contains("Signature="));
    }
}
