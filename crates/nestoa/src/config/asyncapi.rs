//! The `asyncapi` section: the AsyncAPI document and the calls that publish a message.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{Info, OutputFormat, format_of};

/// See `Config::asyncapi`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AsyncApi {
    /// Output file of the AsyncAPI document, relative to the project.
    #[serde(default = "default_asyncapi_output")]
    pub output: PathBuf,
    /// The document's `info`; the top-level `info` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<Info>,
    #[serde(default = "default_content_type")]
    pub default_content_type: String,
    /// Generic envelope types a message payload is unwrapped from, to their
    /// first type argument, at the root of the payload only.
    #[serde(default)]
    pub payload_wrappers: Vec<String>,
    /// The calls that publish a message.
    #[serde(default = "default_publishers")]
    pub publishers: Vec<Publisher>,
}

impl Default for AsyncApi {
    fn default() -> Self {
        Self {
            output: default_asyncapi_output(),
            info: None,
            default_content_type: default_content_type(),
            payload_wrappers: Vec::new(),
            publishers: default_publishers(),
        }
    }
}

impl AsyncApi {
    pub fn output_format(&self) -> OutputFormat {
        format_of(&self.output)
    }
}

/// A method call that publishes a message: `<receiver>.<method>(channel,
/// payload)`. See `AsyncApi::publishers`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Publisher {
    pub method: String,
    /// Type names the receiver (`this.<field>`) must be declared with; any
    /// receiver when empty.
    #[serde(default)]
    pub receiver_types: Vec<String>,
    /// Index of the argument naming the channel.
    #[serde(default)]
    pub channel: usize,
    /// Index of the argument holding the payload.
    #[serde(default = "default_payload_arg")]
    pub payload: usize,
    /// The property of an object-literal payload argument that holds the
    /// message payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_property: Option<String>,
    /// Index of the call's type argument giving the payload type, which wins
    /// over the argument's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_argument: Option<usize>,
}

fn default_asyncapi_output() -> PathBuf {
    PathBuf::from("asyncapi.json")
}

fn default_content_type() -> String {
    "application/json".into()
}

fn default_payload_arg() -> usize {
    1
}

/// `ClientProxy.emit`/`send` and the transport clients extending it.
fn default_publishers() -> Vec<Publisher> {
    let receiver_types: Vec<String> = [
        "ClientProxy",
        "ClientKafka",
        "ClientMqtt",
        "ClientNats",
        "ClientRedis",
        "ClientRMQ",
        "ClientTCP",
    ]
    .map(String::from)
    .to_vec();
    ["emit", "send"]
        .map(|method| Publisher {
            method: method.into(),
            receiver_types: receiver_types.clone(),
            channel: 0,
            payload: default_payload_arg(),
            payload_property: None,
            type_argument: Some(1),
        })
        .to_vec()
}
