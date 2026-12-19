use anyhow::{bail, Context, Result};
use reqwest::Client;

use sharedesk_proto::{
    AuthTokenResponse, BindDeviceRequest, DeviceId, DeviceLookupResponse, DeviceRecord,
    DirectoryEntry, LoginRequest, RegisterAccountRequest,
};

#[derive(Clone)]
pub struct AccountClient {
    base_url: String,
    http: Client,
}

impl AccountClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let is_local = base_url.starts_with("http://127.0.0.1")
            || base_url.starts_with("http://localhost")
            || base_url.starts_with("http://[::1]");
        let http = if is_local {
            Client::builder()
                .no_proxy()
                .build()
                .unwrap_or_else(|_| Client::new())
        } else {
            Client::new()
        };
        Self { base_url, http }
    }

    pub async fn register(
        &self,
        email: String,
        display_name: String,
        password: String,
    ) -> Result<AuthTokenResponse> {
        let resp = self
            .http
            .post(format!("{}/api/v1/auth/register", self.base_url))
            .json(&RegisterAccountRequest {
                email,
                display_name,
                password,
            })
            .send()
            .await
            .context("failed to contact ShareDesk server")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("registration failed ({status}): {text}");
        }
        Ok(resp.json().await?)
    }

    pub async fn login(&self, email: String, password: String) -> Result<AuthTokenResponse> {
        let resp = self
            .http
            .post(format!("{}/api/v1/auth/login", self.base_url))
            .json(&LoginRequest { email, password })
            .send()
            .await
            .context("failed to contact ShareDesk server")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("login failed ({status}): {text}");
        }
        Ok(resp.json().await?)
    }

    pub async fn list_devices(&self, token: &str) -> Result<Vec<DeviceRecord>> {
        let resp = self
            .http
            .get(format!("{}/api/v1/devices", self.base_url))
            .bearer_auth(token)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("list_devices failed ({status}): {text}");
        }
        Ok(resp.json().await?)
    }

    pub async fn bind_device(&self, token: &str, req: BindDeviceRequest) -> Result<()> {
        let resp = self
            .http
            .post(format!("{}/api/v1/devices/bind", self.base_url))
            .bearer_auth(token)
            .json(&req)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("bind_device failed ({status}): {text}");
        }
        Ok(())
    }

    pub async fn unbind_device(&self, token: &str, device_id: DeviceId) -> Result<()> {
        let resp = self
            .http
            .delete(format!(
                "{}/api/v1/devices/{}",
                self.base_url,
                device_id.compact()
            ))
            .bearer_auth(token)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("unbind_device failed ({status}): {text}");
        }
        Ok(())
    }

    pub async fn directory(&self) -> Result<Vec<DirectoryEntry>> {
        let resp = self
            .http
            .get(format!("{}/api/v1/directory", self.base_url))
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("directory failed ({status}): {text}");
        }
        Ok(resp.json().await?)
    }

    pub async fn device_status(&self, device_id: DeviceId) -> Result<DeviceLookupResponse> {
        let resp = self
            .http
            .get(format!(
                "{}/api/v1/devices/{}/status",
                self.base_url,
                device_id.compact()
            ))
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("device_status failed ({status}): {text}");
        }
        Ok(resp.json().await?)
    }
}

