//! RAXOR protocol types: ACP (official SDK pin) + AG-UI wire shapes.
pub use agent_client_protocol as acp;

/// ACP stable protocol version RAXOR speaks in production.
pub const ACP_PROTOCOL_VERSION: u16 = 1;
/// Exact ACP Rust SDK pin (see docs/DECISIONS.md).
pub const ACP_SDK_VERSION: &str = "5.10.0";

#[cfg(test)]
mod tests {
    #[test]
    fn sdk_types_resolve() {
        // Official generated types must resolve; we never invent ACP wire types.
        let v = serde_json::to_value(crate::acp::schema::ProtocolVersion::V1).unwrap();
        assert_eq!(v, serde_json::json!(1));
    }
}
