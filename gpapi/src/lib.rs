//! A library for interacting with the Google Play API.
//!
//! # Getting Started
//!
//! There are two ways to authenticate with the Google Play API:
//!
//! ## Option 1: Using OAuth Token (recommended for personal accounts)
//!
//! First, obtain an OAuth token by visiting the Google
//! [embedded setup page](https://accounts.google.com/EmbeddedSetup)
//! and opening the browser debugging console, logging in, and looking for the `oauth_token` cookie
//! being set on your browser. It starts with `"oauth2_4/"` and can be used once to obtain the
//! `aas_token`:
//!
//! ```rust,no_run
//! use gpapi::Gpapi;
//!
//! # async fn run(email: &str, oauth_token: &str) -> Result<(), gpapi::error::Error> {
//! let mut api = Gpapi::new("sm_a13_5g", email)?;
//! api.request_aas_token(oauth_token).await?;
//! println!("{:?}", api.get_aas_token());
//! # Ok(())
//! # }
//! ```
//!
//! Now, set the `aas_token` and log in:
//!
//! ```rust,no_run
//! use gpapi::Gpapi;
//!
//! # async fn run(email: &str, aas_token: &str) -> Result<(), gpapi::error::Error> {
//! let mut api = Gpapi::new("px_9a", email)?;
//! api.set_aas_token(aas_token);
//! api.login().await?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Option 2: Using AUTH Token directly (for token dispensers)
//!
//! If you have an AUTH token (e.g., from Aurora Store's token dispenser), use it directly without
//! going through the OAuth/AAS flow:
//!
//! ```rust,no_run
//! use gpapi::Gpapi;
//!
//! # async fn run(email: &str, auth_token: &str) -> Result<(), gpapi::error::Error> {
//! let mut api = Gpapi::new("px_9a", email)?;
//! api.set_auth_token(auth_token);
//! api.login().await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Downloading Apps
//!
//! ```rust,no_run
//! use std::path::Path;
//! use gpapi::{DownloadOptions, Gpapi};
//!
//! # async fn run(email: &str, aas_token: &str) -> Result<(), gpapi::error::Error> {
//! let mut api = Gpapi::new("px_9a", email)?;
//! api.set_aas_token(aas_token);
//! api.login().await?;
//!
//! let details = api.details("com.instagram.android").await?;
//! println!("{details:?}");
//!
//! let download_info = api.get_download_info("com.instagram.android", None).await?;
//! println!("{download_info:?}");
//!
//! api.download(
//!     "com.instagram.android",
//!     None,
//!     DownloadOptions::default(),
//!     Path::new("/tmp/testing"),
//!     None,
//! )
//! .await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Advanced Options
//!
//! ## Custom Device Properties
//!
//! Load a custom device properties file (for example exported from Aurora Store's spoof manager):
//!
//! ```rust,no_run
//! use gpapi::Gpapi;
//!
//! # fn run(email: &str) -> Result<(), gpapi::error::Error> {
//! let api = Gpapi::from_device_properties_file("default", email, "/path/to/device.properties")?;
//! # drop(api);
//! # Ok(())
//! # }
//! ```

mod consts;
mod device_parse;
mod download;
pub mod error;

mod builtin_devices {
    include!(concat!(env!("OUT_DIR"), "/devices.rs"));
}

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use configparser::ini::Ini;
use googleplay_protobuf::{
    AcceptTosResponse, AndroidCheckinRequest, AndroidCheckinResponse, BulkDetailsRequest,
    BulkDetailsResponse, DetailsResponse, ResponseWrapper, UploadDeviceConfigRequest,
    UploadDeviceConfigResponse,
};
use prost::Message;
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_LANGUAGE, AUTHORIZATION, CONTENT_TYPE, USER_AGENT,
};
use url::Url;

use crate::device_parse::{parse_device_profile, DeviceProfile};
use crate::error::{Error as GpapiError, ErrorKind as GpapiErrorKind};

pub use crate::download::{
    DownloadCallback, DownloadFile, DownloadInfo, DownloadOptions, ProgressCallback,
};

const H_APP: HeaderName = HeaderName::from_static("app");
const H_DEVICE: HeaderName = HeaderName::from_static("device");
const H_X_DFE_DEVICE_ID: HeaderName = HeaderName::from_static("x-dfe-device-id");
const H_X_DFE_ENCODED_TARGETS: HeaderName = HeaderName::from_static("x-dfe-encoded-targets");
const H_X_DFE_PHENOTYPE: HeaderName = HeaderName::from_static("x-dfe-phenotype");
const H_X_DFE_CLIENT_ID: HeaderName = HeaderName::from_static("x-dfe-client-id");
const H_X_DFE_NETWORK_TYPE: HeaderName = HeaderName::from_static("x-dfe-network-type");
const H_X_DFE_CONTENT_FILTERS: HeaderName = HeaderName::from_static("x-dfe-content-filters");
const H_X_LIMIT_AD_TRACKING: HeaderName = HeaderName::from_static("x-limit-ad-tracking-enabled");
const H_X_AD_ID: HeaderName = HeaderName::from_static("x-ad-id");
const H_X_DFE_USER_LANGUAGES: HeaderName = HeaderName::from_static("x-dfe-userlanguages");
const H_X_DFE_REQUEST_PARAMS: HeaderName = HeaderName::from_static("x-dfe-request-params");
const H_X_DFE_CHECKIN_TOKEN: HeaderName =
    HeaderName::from_static("x-dfe-device-checkin-consistency-token");
const H_X_DFE_CONFIG_TOKEN: HeaderName = HeaderName::from_static("x-dfe-device-config-token");
const H_X_DFE_COOKIE: HeaderName = HeaderName::from_static("x-dfe-cookie");
const H_X_DFE_MCCMCN: HeaderName = HeaderName::from_static("x-dfe-mccmcn");

const FORM_CONTENT_TYPE: HeaderValue =
    HeaderValue::from_static("application/x-www-form-urlencoded");
const PROTO_CONTENT_TYPE: HeaderValue = HeaderValue::from_static("application/x-protobuf");

#[derive(Clone)]
enum AuthState {
    None,
    Aas {
        aas_token: String,
        auth_token: Option<String>,
    },
    ExternalAuth {
        auth_token: String,
    },
}

#[derive(Clone)]
enum TosState {
    None,
    Required(String),
    AcceptedPendingToc,
}

pub struct Gpapi {
    locale: String,
    timezone: String,
    device: DeviceProfile,
    user_agent: HeaderValue,
    email: String,
    auth: AuthState,
    device_config_token: Option<String>,
    device_checkin_consistency_token: Option<String>,
    tos_state: TosState,
    dfe_cookie: Option<String>,
    gsf_id: Option<i64>,
    client: reqwest::Client,
    base_url: Url,
}

impl fmt::Debug for Gpapi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tos_debug = match &self.tos_state {
            TosState::None => None,
            TosState::Required(_) => Some("[REDACTED]"),
            TosState::AcceptedPendingToc => Some("[ACCEPTED_PENDING_TOC]"),
        };
        f.debug_struct("Gpapi")
            .field("locale", &self.locale)
            .field("timezone", &self.timezone)
            .field("device", &self.device)
            .field("email", &self.email)
            .field("aas_token", &self.get_aas_token().map(|_| "[REDACTED]"))
            .field("auth_token", &self.get_auth_token().map(|_| "[REDACTED]"))
            .field("device_config_token", &self.device_config_token)
            .field(
                "device_checkin_consistency_token",
                &self.device_checkin_consistency_token,
            )
            .field("tos_state", &tos_debug)
            .field(
                "dfe_cookie",
                &self.dfe_cookie.as_ref().map(|_| "[REDACTED]"),
            )
            .field("gsf_id", &self.gsf_id)
            .field("base_url", &self.base_url.as_str())
            .finish()
    }
}

fn default_client() -> Result<reqwest::Client, GpapiError> {
    Ok(reqwest::Client::builder()
        .tls_backend_native()
        .https_only(true)
        .connect_timeout(consts::defaults::DEFAULT_CONNECT_TIMEOUT)
        .read_timeout(consts::defaults::DEFAULT_READ_TIMEOUT)
        .build()?)
}

impl Gpapi {
    /// Creates a `Gpapi` client using a built-in device codename and default HTTP client.
    pub fn new(
        device_codename: impl AsRef<str>,
        email: impl Into<String>,
    ) -> Result<Self, GpapiError> {
        Self::with_client(device_codename, email, default_client()?)
    }

    /// Creates a `Gpapi` client using a built-in device codename and caller-supplied `reqwest::Client`.
    pub fn with_client(
        device_codename: impl AsRef<str>,
        email: impl Into<String>,
        client: reqwest::Client,
    ) -> Result<Self, GpapiError> {
        let codename = device_codename.as_ref();
        let device = builtin_devices::load_builtin_device(codename).ok_or_else(|| {
            GpapiError::new(GpapiErrorKind::InvalidDevice(format!(
                "unknown device codename '{codename}'"
            )))
        })?;
        Self::from_profile(device, email.into(), client)
    }

    /// Creates a `Gpapi` client from an external device properties INI file.
    pub fn from_device_properties_file(
        device_codename: impl AsRef<str>,
        email: impl Into<String>,
        device_properties_file: impl AsRef<Path>,
    ) -> Result<Self, GpapiError> {
        let raw = fs::read_to_string(device_properties_file.as_ref())?;
        let mut config = Ini::new();
        config
            .read(raw)
            .map_err(|e| GpapiError::new(GpapiErrorKind::InvalidDevice(e)))?;

        let codename = device_codename.as_ref();
        if !config.sections().iter().any(|s| s == codename) {
            return Err(GpapiError::new(GpapiErrorKind::InvalidDevice(format!(
                "device codename '{codename}' not found in properties file"
            ))));
        }

        let device = parse_device_profile(&config, codename)
            .map_err(|e| GpapiError::new(GpapiErrorKind::InvalidDevice(e)))?;
        Self::from_profile(device, email.into(), default_client()?)
    }

    fn from_profile(
        device: DeviceProfile,
        email: String,
        client: reqwest::Client,
    ) -> Result<Self, GpapiError> {
        let user_agent = HeaderValue::from_str(&device.user_agent)?;
        let base_url = Url::parse(consts::defaults::DEFAULT_BASE_URL)?;
        Ok(Self {
            locale: String::from("en_US"),
            timezone: String::from("UTC"),
            device,
            user_agent,
            email,
            auth: AuthState::None,
            device_config_token: None,
            device_checkin_consistency_token: None,
            tos_state: TosState::None,
            dfe_cookie: None,
            gsf_id: None,
            client,
            base_url,
        })
    }

    /// Replaces the underlying `reqwest::Client`.
    pub fn set_client(&mut self, client: reqwest::Client) {
        self.client = client;
    }

    #[cfg(test)]
    pub(crate) fn set_base_url(&mut self, url: Url) {
        self.base_url = url;
    }

    /// Sets the locale (for example `"en_US"`).
    pub fn set_locale(&mut self, locale: impl Into<String>) {
        self.locale = locale.into();
    }

    /// Sets the time zone (for example `"UTC"`).
    pub fn set_timezone(&mut self, timezone: impl Into<String>) {
        self.timezone = timezone.into();
    }

    /// Sets the AAS token obtained via [`Self::request_aas_token`].
    pub fn set_aas_token(&mut self, aas_token: impl Into<String>) {
        self.auth = AuthState::Aas {
            aas_token: aas_token.into(),
            auth_token: None,
        };
    }

    /// Sets an AUTH token directly (for example from a token dispenser), bypassing AAS exchange.
    pub fn set_auth_token(&mut self, auth_token: impl Into<String>) {
        self.auth = AuthState::ExternalAuth {
            auth_token: auth_token.into(),
        };
    }

    /// Exchanges a one-time OAuth token for an AAS token and stores it on this client.
    pub async fn request_aas_token(
        &mut self,
        oauth_token: impl AsRef<str>,
    ) -> Result<(), GpapiError> {
        let (lang, country) = self.parse_locale();
        let sdk_version = self.device.sdk_version.to_string();
        let gsf_version = self.device.gsf_version.to_string();

        let params = [
            ("lang", lang.as_str()),
            ("google_play_services_version", gsf_version.as_str()),
            ("sdk_version", sdk_version.as_str()),
            ("device_country", country.as_str()),
            ("Email", self.email.as_str()),
            ("service", consts::defaults::DEFAULT_SERVICE),
            ("get_accountid", "1"),
            ("ACCESS_TOKEN", "1"),
            ("callerPkg", consts::defaults::DEFAULT_GMS_PKG),
            ("add_account", "1"),
            ("Token", oauth_token.as_ref()),
            ("callerSig", consts::defaults::DEFAULT_CALLER_SIG),
            ("droidguard_results", "null"),
        ];
        let form_body = form_encode(&params);

        let mut headers = HeaderMap::with_capacity(3);
        headers.insert(
            USER_AGENT,
            HeaderValue::from_static(consts::defaults::DEFAULT_AUTH_USER_AGENT),
        );
        headers.insert(CONTENT_TYPE, FORM_CONTENT_TYPE);
        headers.insert(
            H_APP,
            HeaderValue::from_static(consts::defaults::DEFAULT_GMS_PKG),
        );

        let body_bytes = self
            .execute_request_helper("auth", &[], Some(form_body.into_bytes()), headers, false)
            .await?;

        let body_text = std::str::from_utf8(&body_bytes)
            .map_err(|_| GpapiError::new(GpapiErrorKind::InvalidResponse))?;
        let mut reply = parse_form_reply(body_text);
        let token = reply
            .remove("token")
            .ok_or_else(|| GpapiError::new(GpapiErrorKind::Authentication))?;
        self.set_aas_token(token);
        Ok(())
    }

    /// Returns the stored AAS token, if any.
    pub fn get_aas_token(&self) -> Option<&str> {
        match &self.auth {
            AuthState::Aas { aas_token, .. } => Some(aas_token.as_str()),
            AuthState::None | AuthState::ExternalAuth { .. } => None,
        }
    }

    /// Returns the active AUTH token, if any.
    pub fn get_auth_token(&self) -> Option<&str> {
        match &self.auth {
            AuthState::Aas { auth_token, .. } => auth_token.as_deref(),
            AuthState::ExternalAuth { auth_token } => Some(auth_token.as_str()),
            AuthState::None => None,
        }
    }

    /// Logs in to Google Play using the configured AAS token or external AUTH token.
    ///
    /// When using an AAS token, calling `login` again refreshes the AUTH token.
    pub async fn login(&mut self) -> Result<(), GpapiError> {
        if matches!(self.auth, AuthState::None) {
            return Err(GpapiError::new(GpapiErrorKind::Authentication));
        }

        self.checkin().await?;
        let upload_resp = self
            .upload_device_config()
            .await?
            .and_then(|r| r.upload_device_config_token)
            .ok_or_else(|| GpapiError::new(GpapiErrorKind::InvalidResponse))?;
        self.device_config_token = Some(upload_resp);

        if let AuthState::Aas { aas_token, .. } = &self.auth {
            let aas = aas_token.clone();
            let auth_token = self.request_auth_token(&aas).await?;
            self.auth = AuthState::Aas {
                aas_token: aas,
                auth_token: Some(auth_token),
            };
        }

        self.toc().await
    }

    /// Downloads a package and any selected splits, dex metadata, and additional OBB files.
    pub async fn download(
        &self,
        pkg_name: impl AsRef<str>,
        version_code: Option<i64>,
        options: DownloadOptions,
        dst_path: &Path,
        cb: Option<&DownloadCallback>,
    ) -> Result<(), GpapiError> {
        let pkg = pkg_name.as_ref();
        download::validate_path_segment(pkg)?;
        let download_info = self.get_download_info(pkg, version_code).await?;
        download::download_package(&self.client, pkg, download_info, options, dst_path, cb).await
    }

    /// Retrieves download URLs, hashes, and cookies for a package and optional version code.
    pub async fn get_download_info(
        &self,
        pkg_name: impl AsRef<str>,
        version_code: Option<i64>,
    ) -> Result<DownloadInfo, GpapiError> {
        if self.get_auth_token().is_none() {
            return Err(GpapiError::new(GpapiErrorKind::LoginRequired));
        }
        let pkg = pkg_name.as_ref();
        let vc = match version_code {
            Some(vc) => vc,
            None => self.get_latest_version_for_pkg_name(pkg).await?,
        };
        let vc_str = vc.to_string();
        let query = [("ot", "1"), ("doc", pkg), ("vc", vc_str.as_str())];
        let headers = self.default_headers()?;

        let resp = self
            .execute_request("purchase", &query, Some(Vec::new()), headers)
            .await?;

        if let Some(delivery_token) = resp
            .payload
            .and_then(|p| p.buy_response)
            .and_then(|b| b.encoded_delivery_token)
        {
            return self.delivery(pkg, vc, &delivery_token).await;
        }
        if let Some(msg) = server_error_message(&resp.commands) {
            return Err(GpapiError::new(GpapiErrorKind::ServerMessage(msg)));
        }
        Err(GpapiError::new(GpapiErrorKind::InvalidApp))
    }

    async fn delivery(
        &self,
        pkg_name: &str,
        version_code: i64,
        delivery_token: &str,
    ) -> Result<DownloadInfo, GpapiError> {
        let vc_str = version_code.to_string();
        let query = [
            ("ot", "1"),
            ("doc", pkg_name),
            ("vc", vc_str.as_str()),
            ("dtok", delivery_token),
        ];
        let resp = self
            .execute_request("delivery", &query, None, self.default_headers()?)
            .await?;

        let Some(delivery_response) = resp.payload.and_then(|p| p.delivery_response) else {
            if let Some(msg) = server_error_message(&resp.commands) {
                return Err(GpapiError::new(GpapiErrorKind::ServerMessage(msg)));
            }
            return Err(GpapiError::new(GpapiErrorKind::InvalidApp));
        };

        if let Some(status) = delivery_response.status {
            if status != 1 {
                return Err(GpapiError::new(GpapiErrorKind::ServerMessage(format!(
                    "delivery failed with status {status}"
                ))));
            }
        }

        let Some(data) = delivery_response.app_delivery_data else {
            return Err(GpapiError::new(GpapiErrorKind::InvalidApp));
        };

        let main_apk = data.download_url.map(|url| DownloadFile {
            name: format!("{pkg_name}.apk"),
            url,
            sha256: data.sha256,
            sha1: data.sha1,
            size: data.download_size.and_then(|s| u64::try_from(s).ok()),
        });

        let mut splits = Vec::with_capacity(data.split_delivery_data.len());
        for split in data.split_delivery_data {
            let (Some(split_name), Some(url)) = (split.name, split.download_url) else {
                return Err(GpapiError::new(GpapiErrorKind::InvalidResponse));
            };
            splits.push(DownloadFile {
                name: format!("{pkg_name}.{split_name}.apk"),
                url,
                sha256: split.sha256,
                sha1: split.sha1,
                size: split.download_size.and_then(|s| u64::try_from(s).ok()),
            });
        }

        let mut additional_files = Vec::with_capacity(data.additional_file.len());
        for extra in data.additional_file {
            let (Some(file_type), Some(file_vc), Some(url)) =
                (extra.file_type, extra.version_code, extra.download_url)
            else {
                return Err(GpapiError::new(GpapiErrorKind::InvalidResponse));
            };
            let prefix = if file_type == 0 { "main" } else { "patch" };
            additional_files.push(DownloadFile {
                name: format!("{prefix}.{file_vc}.{pkg_name}.obb"),
                url,
                sha256: None,
                sha1: extra.sha1,
                size: extra.size.and_then(|s| u64::try_from(s).ok()),
            });
        }

        let dex_metadata = data.dex_metadata.and_then(|dm| {
            dm.download_url.map(|url| DownloadFile {
                name: format!("{pkg_name}.dm"),
                url,
                sha256: dm.sha256,
                sha1: None,
                size: dm.download_size.and_then(|s| u64::try_from(s).ok()),
            })
        });

        let auth_cookies = data
            .download_auth_cookie
            .into_iter()
            .filter_map(|c| Some((c.name?, c.value?)))
            .collect();

        Ok(DownloadInfo {
            main_apk,
            splits,
            additional_files,
            dex_metadata,
            auth_cookies,
        })
    }

    async fn get_latest_version_for_pkg_name(&self, pkg_name: &str) -> Result<i64, GpapiError> {
        self.details(pkg_name)
            .await?
            .and_then(|d| d.item)
            .and_then(|i| i.details)
            .and_then(|d| d.app_details)
            .and_then(|a| a.version_code)
            .ok_or_else(|| GpapiError::new(GpapiErrorKind::InvalidApp))
    }

    /// Requests detailed metadata for a single Play Store package.
    pub async fn details(
        &self,
        pkg_name: impl AsRef<str>,
    ) -> Result<Option<DetailsResponse>, GpapiError> {
        if self.get_auth_token().is_none() {
            return Err(GpapiError::new(GpapiErrorKind::LoginRequired));
        }
        let query = [("doc", pkg_name.as_ref())];
        let resp = self
            .execute_request("details", &query, None, self.default_headers()?)
            .await?;
        Ok(resp.payload.and_then(|p| p.details_response))
    }

    /// Requests metadata for multiple Play Store packages in one batch.
    pub async fn bulk_details<I, S>(
        &self,
        pkg_names: I,
    ) -> Result<Option<BulkDetailsResponse>, GpapiError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        if self.get_auth_token().is_none() {
            return Err(GpapiError::new(GpapiErrorKind::LoginRequired));
        }
        let req = BulkDetailsRequest {
            doc_id: pkg_names
                .into_iter()
                .map(|s| s.as_ref().to_owned())
                .collect(),
            include_child_docs: Some(false),
            ..Default::default()
        };
        let mut headers = self.default_headers()?;
        headers.insert(CONTENT_TYPE, PROTO_CONTENT_TYPE);

        let resp = self
            .execute_request("bulkDetails", &[], Some(req.encode_to_vec()), headers)
            .await?;
        Ok(resp.payload.and_then(|p| p.bulk_details_response))
    }

    async fn checkin(&mut self) -> Result<(), GpapiError> {
        let mut checkin = self.device.android_checkin.clone();
        if let Some(build) = checkin.build.as_mut() {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            build.timestamp = Some(secs as i64);
        }

        let req = AndroidCheckinRequest {
            id: Some(0),
            checkin: Some(checkin),
            locale: Some(self.locale.clone()),
            time_zone: Some(self.timezone.clone()),
            version: Some(3),
            device_configuration: Some(self.device.device_configuration.clone()),
            fragment: Some(0),
            ..Default::default()
        };

        let mut headers = self.auth_headers()?;
        headers.insert(CONTENT_TYPE, PROTO_CONTENT_TYPE);

        let bytes = self
            .execute_request_helper("checkin", &[], Some(req.encode_to_vec()), headers, false)
            .await?;
        let resp = AndroidCheckinResponse::decode(bytes)?;
        self.device_checkin_consistency_token = resp.device_checkin_consistency_token;
        self.gsf_id = resp.android_id.map(|id| id as i64);
        Ok(())
    }

    fn default_headers(&self) -> Result<HeaderMap, GpapiError> {
        let mut headers = HeaderMap::with_capacity(18);
        if let Some(auth_token) = self.get_auth_token() {
            headers.insert(
                AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {auth_token}"))?,
            );
        }

        headers.insert(USER_AGENT, self.user_agent.clone());

        if let Some(gsf_id) = self.gsf_id {
            headers.insert(
                H_X_DFE_DEVICE_ID,
                HeaderValue::from_str(&format!("{gsf_id:x}"))?,
            );
        }
        headers.insert(
            ACCEPT_LANGUAGE,
            HeaderValue::from_str(&self.locale.replace('_', "-"))?,
        );
        headers.insert(
            H_X_DFE_ENCODED_TARGETS,
            HeaderValue::from_static(consts::defaults::DEFAULT_DFE_TARGETS),
        );
        headers.insert(
            H_X_DFE_PHENOTYPE,
            HeaderValue::from_static(consts::defaults::DEFAULT_DFE_PHENOTYPE),
        );
        headers.insert(
            H_X_DFE_CLIENT_ID,
            HeaderValue::from_static("am-android-google"),
        );
        headers.insert(H_X_DFE_NETWORK_TYPE, HeaderValue::from_static("4"));
        headers.insert(H_X_DFE_CONTENT_FILTERS, HeaderValue::from_static(""));
        headers.insert(H_X_LIMIT_AD_TRACKING, HeaderValue::from_static("false"));
        headers.insert(H_X_AD_ID, HeaderValue::from_static(""));
        headers.insert(H_X_DFE_USER_LANGUAGES, HeaderValue::from_str(&self.locale)?);
        headers.insert(
            H_X_DFE_REQUEST_PARAMS,
            HeaderValue::from_static("timeoutMs=4000"),
        );
        if let Some(token) = &self.device_checkin_consistency_token {
            headers.insert(H_X_DFE_CHECKIN_TOKEN, HeaderValue::from_str(token)?);
        }
        if let Some(token) = &self.device_config_token {
            headers.insert(H_X_DFE_CONFIG_TOKEN, HeaderValue::from_str(token)?);
        }
        if let Some(cookie) = &self.dfe_cookie {
            headers.insert(H_X_DFE_COOKIE, HeaderValue::from_str(cookie)?);
        }
        if let Some(mcc_mcn) = &self.device.sim_operator {
            headers.insert(H_X_DFE_MCCMCN, HeaderValue::from_str(mcc_mcn)?);
        }
        Ok(headers)
    }

    fn auth_headers(&self) -> Result<HeaderMap, GpapiError> {
        let mut headers = HeaderMap::with_capacity(4);
        headers.insert(
            H_APP,
            HeaderValue::from_static(consts::defaults::DEFAULT_GMS_PKG),
        );
        headers.insert(
            USER_AGENT,
            HeaderValue::from_str(&format!(
                "GoogleAuth/1.4 ({} {})",
                self.device.build_device, self.device.build_id
            ))?,
        );
        if let Some(gsf_id) = self.gsf_id {
            headers.insert(H_DEVICE, HeaderValue::from_str(&format!("{gsf_id:x}"))?);
        }
        Ok(headers)
    }

    fn parse_locale(&self) -> (String, String) {
        let mut parts = self.locale.split(['_', '-']).filter(|s| !s.is_empty());
        let lang = parts
            .next()
            .map(str::to_ascii_lowercase)
            .unwrap_or_else(|| consts::defaults::DEFAULT_LANGUAGE.to_owned());
        let country = parts
            .next()
            .map(str::to_ascii_lowercase)
            .unwrap_or_else(|| consts::defaults::DEFAULT_COUNTRY_CODE.to_owned());
        (lang, country)
    }

    async fn upload_device_config(&self) -> Result<Option<UploadDeviceConfigResponse>, GpapiError> {
        let req = UploadDeviceConfigRequest {
            device_configuration: Some(self.device.device_configuration.clone()),
            ..Default::default()
        };
        let mut headers = self.default_headers()?;
        headers.insert(CONTENT_TYPE, PROTO_CONTENT_TYPE);

        let resp = self
            .execute_request(
                "uploadDeviceConfig",
                &[],
                Some(req.encode_to_vec()),
                headers,
            )
            .await?;
        Ok(resp.payload.and_then(|p| p.upload_device_config_response))
    }

    async fn request_auth_token(&self, aas_token: &str) -> Result<String, GpapiError> {
        let (lang, country) = self.parse_locale();
        let sdk_version = self.device.sdk_version.to_string();
        let gsf_version = self.device.gsf_version.to_string();
        let android_id = self.gsf_id.map(|id| format!("{id:x}"));

        let mut params: Vec<(&str, &str)> = Vec::with_capacity(16);
        if let Some(id) = android_id.as_deref() {
            params.push(("androidId", id));
        }
        params.extend_from_slice(&[
            ("sdk_version", sdk_version.as_str()),
            ("Email", self.email.as_str()),
            ("google_play_services_version", gsf_version.as_str()),
            ("device_country", country.as_str()),
            ("lang", lang.as_str()),
            ("callerSig", consts::defaults::DEFAULT_CALLER_SIG),
            ("app", consts::defaults::DEFAULT_VENDING_PKG),
            ("client_sig", consts::defaults::DEFAULT_CLIENT_SIG),
            ("callerPkg", consts::defaults::DEFAULT_GMS_PKG),
            ("Token", aas_token),
            ("oauth2_foreground", "1"),
            ("token_request_options", "CAA4AVAB"),
            ("check_email", "1"),
            ("system_partition", "1"),
            (
                "service",
                "oauth2:https://www.googleapis.com/auth/googleplay",
            ),
        ]);
        let form_body = form_encode(&params);

        let mut headers = self.auth_headers()?;
        headers.insert(CONTENT_TYPE, FORM_CONTENT_TYPE);

        let bytes = self
            .execute_request_helper("auth", &[], Some(form_body.into_bytes()), headers, false)
            .await?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| GpapiError::new(GpapiErrorKind::InvalidResponse))?;
        let mut reply = parse_form_reply(text);
        reply
            .remove("auth")
            .ok_or_else(|| GpapiError::new(GpapiErrorKind::Authentication))
    }

    async fn toc(&mut self) -> Result<(), GpapiError> {
        let resp = self
            .execute_request("toc", &[], None, self.default_headers()?)
            .await?;
        let toc_response = resp
            .payload
            .and_then(|p| p.toc_response)
            .ok_or_else(|| GpapiError::new(GpapiErrorKind::InvalidResponse))?;

        if let Some(cookie) = toc_response.cookie {
            self.dfe_cookie = Some(cookie);
        }
        if toc_response.tos_token.is_some() || toc_response.tos_content.is_some() {
            if let Some(token) = toc_response.tos_token {
                self.tos_state = TosState::Required(token);
            }
            return Err(GpapiError::new(GpapiErrorKind::TermsOfService));
        }
        if self.dfe_cookie.is_some() {
            self.tos_state = TosState::None;
            Ok(())
        } else {
            Err(GpapiError::new(GpapiErrorKind::InvalidResponse))
        }
    }

    /// Accepts the Google Play Terms of Service after [`Self::login`] returns
    /// [`GpapiErrorKind::TermsOfService`], then completes `toc` setup if no DFE cookie was stored.
    ///
    /// If `acceptTos` succeeds and the follow-up `toc` request fails, calling `accept_tos` again
    /// retries `toc` without replaying `acceptTos`.
    pub async fn accept_tos(&mut self) -> Result<Option<AcceptTosResponse>, GpapiError> {
        let tos_token = match &self.tos_state {
            TosState::Required(token) => token.clone(),
            TosState::AcceptedPendingToc => {
                if self.dfe_cookie.is_none() {
                    self.toc().await?;
                } else {
                    self.tos_state = TosState::None;
                }
                return Ok(None);
            }
            TosState::None => {
                return Err(GpapiError::from(
                    "ToS token must be set by `toc` call first.",
                ));
            }
        };

        let form_body = form_encode(&[("tost", tos_token.as_str()), ("toscme", "false")]);
        let mut headers = self.default_headers()?;
        headers.insert(CONTENT_TYPE, FORM_CONTENT_TYPE);

        let resp = self
            .execute_request("acceptTos", &[], Some(form_body.into_bytes()), headers)
            .await?;
        self.tos_state = TosState::AcceptedPendingToc;

        if self.dfe_cookie.is_none() {
            self.toc().await?;
        } else {
            self.tos_state = TosState::None;
        }
        Ok(resp.payload.and_then(|p| p.accept_tos_response))
    }

    async fn execute_request(
        &self,
        endpoint: &str,
        query: &[(&str, &str)],
        body: Option<Vec<u8>>,
        headers: HeaderMap,
    ) -> Result<ResponseWrapper, GpapiError> {
        let bytes = self
            .execute_request_helper(endpoint, query, body, headers, true)
            .await?;
        let resp = ResponseWrapper::decode(bytes)?;
        if resp.payload.is_none() {
            if let Some(msg) = server_error_message(&resp.commands) {
                return Err(GpapiError::new(GpapiErrorKind::ServerMessage(msg)));
            }
        }
        Ok(resp)
    }

    async fn execute_request_helper(
        &self,
        endpoint: &str,
        query: &[(&str, &str)],
        body: Option<Vec<u8>>,
        headers: HeaderMap,
        fdfe: bool,
    ) -> Result<Bytes, GpapiError> {
        let path = if fdfe {
            format!("fdfe/{endpoint}")
        } else {
            endpoint.to_owned()
        };
        let mut url = self.base_url.join(&path)?;

        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }

        let req = match body {
            Some(bytes) => self.client.post(url).body(bytes),
            None => self.client.get(url),
        };
        let res = req
            .headers(headers)
            .timeout(consts::defaults::DEFAULT_API_TIMEOUT)
            .send()
            .await?;

        let status = res.status();
        let bytes = res.bytes().await?;
        if !status.is_success() {
            let message = String::from_utf8_lossy(&bytes)
                .chars()
                .take(512)
                .collect::<String>();
            return Err(GpapiError::new(GpapiErrorKind::HttpStatus {
                status: status.as_u16(),
                message,
            }));
        }
        Ok(bytes)
    }
}

fn server_error_message(commands: &Option<googleplay_protobuf::ServerCommands>) -> Option<String> {
    commands
        .as_ref()
        .and_then(|c| c.display_error_message.as_ref())
        .filter(|m| !m.is_empty())
        .cloned()
}

fn parse_form_reply(data: &str) -> HashMap<String, String> {
    let mut form_resp = HashMap::new();
    for line in data.lines() {
        if let Some((key, val)) = line.split_once('=') {
            if !key.is_empty() {
                form_resp.insert(key.to_ascii_lowercase(), val.to_owned());
            }
        }
    }
    form_resp
}

fn form_encode(params: &[(&str, &str)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in params {
        serializer.append_pair(k, v);
    }
    serializer.finish()
}

#[cfg(test)]
mod tests;
