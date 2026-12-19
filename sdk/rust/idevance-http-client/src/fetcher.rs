use crate::error::IdevanceHttpError;
use crate::models::TokenInfo;
use crate::transport::HttpTransport;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone)]
pub struct ClientCredentialsFetcher {
    transport: Arc<dyn HttpTransport>,
    token_endpoint: String,
}

impl ClientCredentialsFetcher {
    pub fn new(transport: Arc<dyn HttpTransport>, token_endpoint: impl Into<String>) -> Self {
        Self {
            transport,
            token_endpoint: token_endpoint.into(),
        }
    }

    pub async fn fetch(
        &self,
        client_id: &str,
        client_secret: &str,
    ) -> Result<TokenInfo, IdevanceHttpError> {
        let mut form: HashMap<String, String> = HashMap::new();
        form.insert("grant_type".into(), "client_credentials".into());
        form.insert("client_id".into(), client_id.into());
        form.insert("client_secret".into(), client_secret.into());

        let resp = self
            .transport
            .post_form(&self.token_endpoint, &form)
            .await?;

        if !(200..300).contains(&resp.status) {
            return Err(crate::classify_status_error(
                resp.status,
                &resp.body,
                "client_credentials",
            ));
        }

        let info: TokenInfo = serde_json::from_str(&resp.body)
            .map_err(|e| IdevanceHttpError::Network(format!("parse token response: {}", e)))?;
        if info.access_token.is_empty() {
            return Err(IdevanceHttpError::Auth {
                status: resp.status,
                message: "token response missing access_token".into(),
                // The token response may contain refresh_token or echoed secrets.
                // Do not retain the raw response in a public error value.
                details: None,
            });
        }
        Ok(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{HttpResponse, HttpTransport};
    use async_trait::async_trait;

    struct TokenResponseTransport {
        body: String,
    }

    #[async_trait]
    impl HttpTransport for TokenResponseTransport {
        async fn post_form(
            &self,
            _url: &str,
            _form: &HashMap<String, String>,
        ) -> Result<HttpResponse, IdevanceHttpError> {
            Ok(HttpResponse {
                status: 200,
                body: self.body.clone(),
            })
        }

        async fn post_json(
            &self,
            _url: &str,
            _bearer: Option<&str>,
            _json_body: &str,
        ) -> Result<HttpResponse, IdevanceHttpError> {
            unreachable!("test transport only serves token form requests")
        }

        async fn get(
            &self,
            _url: &str,
            _bearer: Option<&str>,
        ) -> Result<HttpResponse, IdevanceHttpError> {
            unreachable!("test transport only serves token form requests")
        }
    }

    #[tokio::test]
    async fn empty_access_token_does_not_leak_refresh_token_in_error() {
        let refresh_token = "REFRESH_TOKEN_SENTINEL_7d1b";
        let client_secret = "CLIENT_SECRET_SENTINEL_9a2c";
        // The server echoes both credential fields back in the token response.
        // Neither may reach the public error via `details`, Debug or Display.
        let transport = Arc::new(TokenResponseTransport {
            body: format!(
                r#"{{"access_token":"","refresh_token":"{}","client_secret":"{}","token_type":"Bearer","expires_in":3600}}"#,
                refresh_token, client_secret
            ),
        });
        let fetcher = ClientCredentialsFetcher::new(transport, "http://token-service/tokens");

        let err = fetcher
            .fetch("client-id", client_secret)
            .await
            .expect_err("empty access_token must be rejected");
        let details = match &err {
            IdevanceHttpError::Auth { details, .. } => details,
            other => panic!("unexpected error variant: {other:?}"),
        };
        assert_eq!(
            details, &None,
            "details must not retain the token response body"
        );
        let debug = format!("{err:?}");
        let display = err.to_string();
        assert!(
            !debug.contains(refresh_token),
            "Debug leaked refresh token: {debug}"
        );
        assert!(
            !display.contains(refresh_token),
            "Display leaked refresh token: {display}"
        );
        assert!(
            !debug.contains(client_secret),
            "Debug leaked client secret: {debug}"
        );
        assert!(
            !display.contains(client_secret),
            "Display leaked client secret: {display}"
        );
    }
}
