//! Loopback Xray control-plane client.
//!
//! The generated bindings come from the vendored Xray protos; see
//! `proto/xray/README.md`. This client only talks to `127.0.0.1`/`::1` and is
//! used by [`crate::xray_sync::XraySync`] to mirror panel users.

#![allow(dead_code)]

pub mod generated {
    include!(concat!(env!("OUT_DIR"), "/_includes.rs"));
}

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use prost::Message as ProstMessage;
use tonic::transport::{Channel, Endpoint};
use uuid::Uuid;

use crate::xray_sync::XrayApi;

use generated::xray::{
    app::{
        proxyman::command::{
            AddOutboundRequest, AddUserOperation, AlterInboundRequest, GetInboundUserRequest,
            RemoveOutboundRequest, RemoveUserOperation,
            handler_service_client::HandlerServiceClient,
        },
        router::{
            Config as RouterConfig, RoutingRule,
            command::{
                AddRuleRequest, RemoveRuleRequest, routing_service_client::RoutingServiceClient,
            },
            routing_rule::TargetTag,
        },
    },
    common::{
        net::{IpOrDomain, ip_or_domain::Address},
        protocol::{ServerEndpoint, User},
        serial::TypedMessage,
    },
    core::OutboundHandlerConfig,
    proxy::vless::{Account, outbound::Config as VlessOutboundConfig},
};

#[derive(Debug, Clone)]
pub struct XrayApiConfig {
    pub endpoint: String,
    pub inbound_tag: String,
    pub timeout: Duration,
}

impl Default for XrayApiConfig {
    fn default() -> Self {
        Self {
            endpoint: "http://127.0.0.1:10085".to_owned(),
            inbound_tag: "xhttp-in".to_owned(),
            timeout: Duration::from_secs(5),
        }
    }
}

pub struct XrayGrpcApi {
    handler: HandlerServiceClient<Channel>,
    routing: RoutingServiceClient<Channel>,
    inbound_tag: String,
}

impl XrayGrpcApi {
    pub async fn connect(config: XrayApiConfig) -> Result<Self> {
        ensure_loopback(&config.endpoint)?;
        let channel = Endpoint::from_shared(config.endpoint.clone())
            .with_context(|| format!("invalid xray api endpoint {}", config.endpoint))?
            .timeout(config.timeout)
            .connect()
            .await
            .context("connect xray api")?;
        Ok(Self {
            handler: HandlerServiceClient::new(channel.clone()),
            routing: RoutingServiceClient::new(channel),
            inbound_tag: config.inbound_tag,
        })
    }
}

impl XrayApi for XrayGrpcApi {
    async fn add_outbound(
        &self,
        tag: &str,
        uuid: Uuid,
        bridge_port: u16,
        encryption: &str,
    ) -> Result<()> {
        let mut client = self.handler.clone();
        if let Err(error) = client
            .remove_outbound(RemoveOutboundRequest {
                tag: tag.to_owned(),
            })
            .await
        {
            tracing::debug!(tag, error = %error, "xray outbound absent before upsert");
        }
        client
            .add_outbound(add_outbound_request(tag, uuid, bridge_port, encryption)?)
            .await
            .context("xray add_outbound")?;
        Ok(())
    }

    async fn add_outbound_fresh(
        &self,
        tag: &str,
        uuid: Uuid,
        bridge_port: u16,
        encryption: &str,
    ) -> Result<()> {
        // Sidecar restarted empty: no remove-before-add is needed.
        let mut client = self.handler.clone();
        client
            .add_outbound(add_outbound_request(tag, uuid, bridge_port, encryption)?)
            .await
            .context("xray add_outbound")?;
        Ok(())
    }

    async fn remove_outbound(&self, tag: &str) -> Result<()> {
        let mut client = self.handler.clone();
        client
            .remove_outbound(RemoveOutboundRequest {
                tag: tag.to_owned(),
            })
            .await
            .context("xray remove_outbound")?;
        Ok(())
    }

    async fn add_routing(&self, tag: &str, email: &str, outbound_tag: &str) -> Result<()> {
        let mut client = self.routing.clone();
        if let Err(error) = client
            .remove_rule(RemoveRuleRequest {
                rule_tag: tag.to_owned(),
            })
            .await
        {
            tracing::debug!(tag, error = %error, "xray routing rule absent before upsert");
        }
        client
            .add_rule(add_rule_request(tag, email, outbound_tag))
            .await
            .context("xray add_rule")?;
        Ok(())
    }

    async fn add_routing_fresh(&self, tag: &str, email: &str, outbound_tag: &str) -> Result<()> {
        let mut client = self.routing.clone();
        client
            .add_rule(add_rule_request(tag, email, outbound_tag))
            .await
            .context("xray add_rule")?;
        Ok(())
    }

    async fn remove_routing(&self, tag: &str) -> Result<()> {
        let mut client = self.routing.clone();
        client
            .remove_rule(RemoveRuleRequest {
                rule_tag: tag.to_owned(),
            })
            .await
            .context("xray remove_rule")?;
        Ok(())
    }

    async fn add_inbound_user(&self, email: &str, uuid: Uuid) -> Result<()> {
        let mut client = self.handler.clone();
        if let Err(error) = client
            .alter_inbound(remove_user_request(&self.inbound_tag, email))
            .await
        {
            tracing::debug!(email, error = %error, "xray user absent before upsert");
        }
        client
            .alter_inbound(add_user_request(&self.inbound_tag, email, uuid)?)
            .await
            .context("xray add inbound user")?;
        Ok(())
    }

    async fn add_inbound_user_fresh(&self, email: &str, uuid: Uuid) -> Result<()> {
        let mut client = self.handler.clone();
        client
            .alter_inbound(add_user_request(&self.inbound_tag, email, uuid)?)
            .await
            .context("xray add inbound user")?;
        Ok(())
    }

    async fn remove_inbound_user(&self, email: &str) -> Result<()> {
        let mut client = self.handler.clone();
        client
            .alter_inbound(remove_user_request(&self.inbound_tag, email))
            .await
            .context("xray remove inbound user")?;
        Ok(())
    }

    async fn inbound_users_count(&self, inbound_tag: &str) -> Result<u64> {
        let mut client = self.handler.clone();
        let response = client
            .get_inbound_users_count(GetInboundUserRequest {
                tag: inbound_tag.to_owned(),
                email: String::new(),
            })
            .await
            .context("xray get_inbound_users_count")?
            .into_inner();
        u64::try_from(response.count).context("xray inbound user count is negative")
    }

    async fn inbound_users(&self, inbound_tag: &str) -> Result<Vec<String>> {
        let mut client = self.handler.clone();
        let response = client
            .get_inbound_users(GetInboundUserRequest {
                tag: inbound_tag.to_owned(),
                email: String::new(),
            })
            .await
            .context("xray get_inbound_users")?
            .into_inner();
        Ok(response.users.into_iter().map(|user| user.email).collect())
    }
}

fn ensure_loopback(endpoint: &str) -> Result<()> {
    let rest = endpoint
        .strip_prefix("http://")
        .ok_or_else(|| anyhow!("xray api endpoint must use http://"))?;
    let host_port = rest.split('/').next().unwrap_or(rest);
    let host = if host_port.starts_with('[') {
        host_port
            .split(']')
            .next()
            .unwrap_or_default()
            .trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or_default()
    };
    if matches!(host, "127.0.0.1" | "localhost" | "::1") {
        Ok(())
    } else {
        bail!("xray api endpoint must be loopback, got {host:?}");
    }
}

fn typed_message<T: ProstMessage>(type_url: &str, message: &T) -> TypedMessage {
    TypedMessage {
        r#type: type_url.to_owned(),
        value: message.encode_to_vec(),
    }
}

struct ParsedEncryption {
    encryption: String,
    xor_mode: u32,
    seconds: u32,
    padding: String,
}

fn parse_encryption(value: &str) -> Result<ParsedEncryption> {
    if value.is_empty() {
        return Ok(ParsedEncryption {
            encryption: String::new(),
            xor_mode: 0,
            seconds: 0,
            padding: String::new(),
        });
    }
    if value == "none" {
        return Ok(ParsedEncryption {
            encryption: "none".to_owned(),
            xor_mode: 0,
            seconds: 0,
            padding: String::new(),
        });
    }
    let parts: Vec<&str> = value.split('.').collect();
    if parts.len() < 4 || parts[0] != "mlkem768x25519plus" {
        bail!("unsupported VLESS encryption");
    }
    let xor_mode = match parts[1] {
        "native" => 0,
        "xorpub" => 1,
        "random" => 2,
        _ => bail!("unsupported VLESS encryption mode"),
    };
    let seconds = match parts[2] {
        "1rtt" => 0,
        "0rtt" => 1,
        _ => bail!("unsupported VLESS encryption RTT"),
    };
    let mut padding_len = 0;
    for part in &parts[3..] {
        if part.len() < 20 {
            padding_len += part.len() + 1;
            continue;
        }
        let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(part)
            .map_err(|_| anyhow!("invalid VLESS encryption key"))?;
        if decoded.len() != 32 && decoded.len() != 1184 {
            bail!("invalid VLESS encryption key length {}", decoded.len());
        }
    }
    let start = 27 + parts[2].len();
    if value.len() < start {
        bail!("invalid VLESS encryption string");
    }
    let mut encryption = value[start..].to_owned();
    let mut padding = String::new();
    if padding_len > 0 {
        if encryption.len() < padding_len {
            bail!("invalid VLESS encryption padding");
        }
        padding = encryption[..padding_len - 1].to_owned();
        encryption = encryption[padding_len..].to_owned();
    }
    Ok(ParsedEncryption {
        encryption,
        xor_mode,
        seconds,
        padding,
    })
}

fn vless_account(uuid: Uuid, encryption: &str) -> Result<Account> {
    let parsed = parse_encryption(encryption)?;
    Ok(Account {
        id: uuid.to_string(),
        flow: String::new(),
        encryption: parsed.encryption,
        xor_mode: parsed.xor_mode,
        seconds: parsed.seconds,
        padding: parsed.padding,
        ..Account::default()
    })
}

fn inbound_user(email: &str, uuid: Uuid) -> Result<User> {
    Ok(User {
        level: 0,
        email: email.to_owned(),
        account: Some(typed_message(
            "xray.proxy.vless.Account",
            &vless_account(uuid, "")?,
        )),
    })
}

fn add_user_request(inbound_tag: &str, email: &str, uuid: Uuid) -> Result<AlterInboundRequest> {
    let operation = AddUserOperation {
        user: Some(inbound_user(email, uuid)?),
    };
    Ok(AlterInboundRequest {
        tag: inbound_tag.to_owned(),
        operation: Some(typed_message(
            "xray.app.proxyman.command.AddUserOperation",
            &operation,
        )),
    })
}

fn remove_user_request(inbound_tag: &str, email: &str) -> AlterInboundRequest {
    let operation = RemoveUserOperation {
        email: email.to_owned(),
    };
    AlterInboundRequest {
        tag: inbound_tag.to_owned(),
        operation: Some(typed_message(
            "xray.app.proxyman.command.RemoveUserOperation",
            &operation,
        )),
    }
}

fn add_outbound_request(
    tag: &str,
    uuid: Uuid,
    bridge_port: u16,
    encryption: &str,
) -> Result<AddOutboundRequest> {
    let account = vless_account(uuid, encryption)?;
    let vnext = ServerEndpoint {
        address: Some(IpOrDomain {
            address: Some(Address::Ip(vec![127, 0, 0, 1])),
        }),
        port: u32::from(bridge_port),
        user: Some(User {
            level: 0,
            email: String::new(),
            account: Some(typed_message("xray.proxy.vless.Account", &account)),
        }),
    };
    let config = VlessOutboundConfig {
        vnext: Some(vnext),
        multiplex: None,
    };
    let outbound = OutboundHandlerConfig {
        tag: tag.to_owned(),
        sender_settings: None,
        proxy_settings: Some(typed_message("xray.proxy.vless.outbound.Config", &config)),
        expire: 0,
        comment: String::new(),
    };
    Ok(AddOutboundRequest {
        outbound: Some(outbound),
    })
}

fn add_rule_request(rule_tag: &str, email: &str, outbound_tag: &str) -> AddRuleRequest {
    let rule = RoutingRule {
        rule_tag: rule_tag.to_owned(),
        user_email: vec![email.to_owned()],
        target_tag: Some(TargetTag::Tag(outbound_tag.to_owned())),
        ..RoutingRule::default()
    };
    let config = RouterConfig {
        rule: vec![rule],
        ..RouterConfig::default()
    };
    AddRuleRequest {
        config: Some(typed_message("xray.app.router.Config", &config)),
        should_append: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    #[test]
    fn rejects_non_loopback_endpoints() {
        assert!(ensure_loopback("http://127.0.0.1:10085").is_ok());
        assert!(ensure_loopback("http://[::1]:10085").is_ok());
        assert!(ensure_loopback("http://localhost:10085").is_ok());
        assert!(ensure_loopback("http://10.0.0.1:10085").is_err());
        assert!(ensure_loopback("https://127.0.0.1:10085").is_err());
    }

    #[test]
    fn add_user_request_encodes_vless_account() {
        let request =
            add_user_request("xhttp-in", "user:7", Uuid::nil()).expect("add user request");
        assert_eq!(request.tag, "xhttp-in");
        let operation = request.operation.expect("operation");
        assert_eq!(
            operation.r#type,
            "xray.app.proxyman.command.AddUserOperation"
        );
        let decoded = AddUserOperation::decode(operation.value.as_slice()).expect("decode");
        let user = decoded.user.expect("user");
        assert_eq!(user.email, "user:7");
        let account = user.account.expect("account");
        assert_eq!(account.r#type, "xray.proxy.vless.Account");
        let account = Account::decode(account.value.as_slice()).expect("decode account");
        assert_eq!(account.id, Uuid::nil().to_string());
        assert!(account.encryption.is_empty());
    }

    #[test]
    fn add_outbound_request_encodes_loopback_bridge() {
        let key = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
        let encryption = format!("mlkem768x25519plus.native.1rtt.{key}");
        let request = add_outbound_request("xhttp-out-7", Uuid::nil(), 22010, &encryption)
            .expect("add outbound request");
        let outbound = request.outbound.expect("outbound");
        assert_eq!(outbound.tag, "xhttp-out-7");
        assert!(outbound.sender_settings.is_none());
        let proxy = outbound.proxy_settings.expect("proxy settings");
        assert_eq!(proxy.r#type, "xray.proxy.vless.outbound.Config");
        let config = VlessOutboundConfig::decode(proxy.value.as_slice()).expect("decode config");
        let vnext = config.vnext.expect("vnext");
        assert_eq!(vnext.port, 22010);
        assert_eq!(
            vnext.address.expect("address").address,
            Some(Address::Ip(vec![127, 0, 0, 1]))
        );
        let user = vnext.user.expect("user");
        assert_eq!(user.email, "");
        let account = user.account.expect("account");
        let account = Account::decode(account.value.as_slice()).expect("decode account");
        assert_eq!(account.id, Uuid::nil().to_string());
        assert_eq!(account.encryption, key);
        assert_eq!(account.xor_mode, 0);
        assert_eq!(account.seconds, 0);
        assert!(account.padding.is_empty());
    }

    #[test]
    fn parses_vless_encryption_for_grpc_account() {
        let key = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
        let native =
            parse_encryption(&format!("mlkem768x25519plus.native.1rtt.{key}")).expect("native");
        assert_eq!(native.encryption, key);
        assert_eq!(native.xor_mode, 0);
        assert_eq!(native.seconds, 0);
        assert!(native.padding.is_empty());

        let xorpub =
            parse_encryption(&format!("mlkem768x25519plus.xorpub.0rtt.{key}")).expect("xorpub");
        assert_eq!(xorpub.encryption, key);
        assert_eq!(xorpub.xor_mode, 1);
        assert_eq!(xorpub.seconds, 1);

        let random =
            parse_encryption(&format!("mlkem768x25519plus.random.1rtt.{key}")).expect("random");
        assert_eq!(random.xor_mode, 2);
        assert_eq!(random.seconds, 0);

        assert_eq!(parse_encryption("none").expect("none").encryption, "none");
        assert!(parse_encryption("").expect("empty").encryption.is_empty());

        assert!(parse_encryption("mlkem768x25519plus.native.bad.KEY").is_err());
        assert!(parse_encryption("mlkem768x25519plus.bad.1rtt.KEY").is_err());
        assert!(parse_encryption("mlkem768x25519plus.native.1rtt.dG9vLXNob3J0").is_err());
    }

    #[test]
    fn add_rule_request_encodes_user_email() {
        let request = add_rule_request("xhttp-route-7", "user:7", "xhttp-out-7");
        assert!(request.should_append);
        let config = request.config.expect("config");
        assert_eq!(config.r#type, "xray.app.router.Config");
        let config = RouterConfig::decode(config.value.as_slice()).expect("decode config");
        let rule = config.rule.first().expect("rule");
        assert_eq!(rule.rule_tag, "xhttp-route-7");
        assert_eq!(rule.user_email, vec!["user:7".to_owned()]);
        assert_eq!(
            rule.target_tag,
            Some(TargetTag::Tag("xhttp-out-7".to_owned()))
        );
    }

    #[tokio::test]
    #[ignore = "requires a live loopback Xray API"]
    async fn live_xray_api_smoke() {
        let endpoint = std::env::var("XRAY_API_ENDPOINT")
            .unwrap_or_else(|_| "http://127.0.0.1:10085".to_owned());
        let inbound_tag =
            std::env::var("XRAY_API_INBOUND").unwrap_or_else(|_| "xhttp-in".to_owned());
        let uuid = Uuid::parse_str(
            &std::env::var("XRAY_API_UUID")
                .unwrap_or_else(|_| "11111111-1111-1111-1111-111111111111".to_owned()),
        )
        .expect("uuid");
        let api = XrayGrpcApi::connect(XrayApiConfig {
            endpoint,
            inbound_tag,
            timeout: Duration::from_secs(5),
        })
        .await
        .expect("connect xray api");
        api.add_outbound("smoke-out", uuid, 22010, "none")
            .await
            .expect("add outbound");
        api.add_routing("smoke-route", "user:smoke", "smoke-out")
            .await
            .expect("add routing");
        api.add_inbound_user("user:smoke", uuid)
            .await
            .expect("add user");
        api.remove_inbound_user("user:smoke")
            .await
            .expect("remove user");
        api.remove_routing("smoke-route")
            .await
            .expect("remove routing");
        api.remove_outbound("smoke-out")
            .await
            .expect("remove outbound");
    }
}
