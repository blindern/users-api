use std::{collections::HashMap, env, fs::File, io::ErrorKind};

use anyhow::{Context, Result};

pub struct Config {
    /// Signs requests, and is also accepted as a bearer token.
    pub key: String,
    /// Only turn off during local development.
    pub enforce_auth: bool,
    pub ldap: LdapConfig,
}

pub struct LdapConfig {
    /// Any server. Checks passwords, and is the fallback for reads.
    pub url: String,
    pub master_url: String,
    pub admin_password: String,
    pub ca_pem: Vec<u8>,
}

impl Config {
    /// Environment variables take precedence over `overrides.properties`.
    pub fn load() -> Result<Self> {
        let file = match File::open("overrides.properties") {
            Ok(file) => java_properties::read(file).context("reading overrides.properties")?,
            Err(e) if e.kind() == ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(e).context("opening overrides.properties"),
        };
        let get = |name: &str| {
            env::var(format!("USERS_API_{}", name.replace('-', "_").to_uppercase()))
                .ok()
                .or_else(|| file.get(&format!("users-api.{name}")).cloned())
        };
        let require = |name: &str| {
            get(name)
                .filter(|value| !value.is_empty())
                .with_context(|| format!("users-api.{name} is not configured"))
        };
        let server = |name: &str, default: &str| get(name).unwrap_or_else(|| default.to_owned());

        Ok(Self {
            key: require("hmac-key")?,
            enforce_auth: get("enforce-auth").as_deref() != Some("false"),
            ldap: LdapConfig {
                url: server("ldap-url", "ldap://ldap.zt.foreningenbs.no"),
                master_url: server("ldap-master-url", "ldap://ldap-master.zt.foreningenbs.no"),
                admin_password: require("ldap-admin-password")?,
                ca_pem: match get("ldap-ca-file") {
                    Some(path) => std::fs::read(path).context("reading the LDAP CA file")?,
                    None => include_bytes!("../ca.crt").to_vec(),
                },
            },
        })
    }
}
