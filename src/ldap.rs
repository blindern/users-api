use std::{collections::HashSet, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use ldap3::{LdapConnAsync, LdapConnSettings, Mod, Scope, SearchEntry, dn_escape, ldap_escape};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, pem::PemObject},
};
use tokio::sync::Mutex;
use tracing::{instrument, warn};

use crate::{
    config::LdapConfig,
    directory::{Directory, Group, Ref, User},
};

const USERS_DN: &str = "ou=Users,dc=foreningenbs,dc=no";
const GROUPS_DN: &str = "ou=Groups,dc=foreningenbs,dc=no";
const ADMIN_DN: &str = "cn=admin,dc=foreningenbs,dc=no";

const SAMBA_SID_PREFIX: &str = "S-1-5-21-3661172500-3094412630-135700027";

const IGNORED_GROUPS: [&str; 9] = [
    "Account Operators",
    "Administrators",
    "Backup Operators",
    "Domain Admins",
    "Domain Computers",
    "Domain Guests",
    "Domain Users",
    "Print Operators",
    "Replicators",
];

const NO_SUCH_ATTRIBUTE: u32 = 16;
const ATTRIBUTE_OR_VALUE_EXISTS: u32 = 20;
const INAPPROPRIATE_AUTHENTICATION: u32 = 48;
const INVALID_CREDENTIALS: u32 = 49;

/// Leaves time to try another server before the request times out.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Ldap {
    config: LdapConfig,
    tls: Arc<ClientConfig>,
    /// Keeps two requests from picking the same user ID or email address.
    user_write: Mutex<()>,
}

#[derive(Clone, Copy, Debug)]
pub enum Server {
    Any,
    Master,
}

pub struct NewUser<'a> {
    pub username: &'a str,
    pub first_name: &'a str,
    pub last_name: &'a str,
    pub email: &'a str,
    pub phone: Option<&'a str>,
    pub password_hash: Option<&'a str>,
}

/// `None` leaves a field as is. `Some(None)` removes it.
#[derive(Default)]
pub struct UserChanges<'a> {
    pub first_name: Option<&'a str>,
    pub last_name: Option<&'a str>,
    pub email: Option<&'a str>,
    pub phone: Option<Option<&'a str>>,
    pub password_hash: Option<Option<&'a str>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum UserWrite {
    Done,
    UsernameTaken,
    EmailTaken,
}

#[derive(Clone, Copy, Debug)]
pub enum Role {
    Member,
    Owner,
}

#[derive(Clone, Copy, Debug)]
pub enum Change {
    Add,
    Remove,
}

impl Ldap {
    pub fn new(config: LdapConfig) -> Result<Self> {
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(&config.ca_pem).context("parsing the LDAP CA")?)?;
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let tls = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self { config, tls: Arc::new(tls), user_write: Mutex::new(()) })
    }

    #[instrument(skip_all)]
    pub async fn verify_password(&self, username: &str, password: &str) -> Result<bool> {
        let mut connection = self.connect(Server::Any).await?;
        let result = connection.0.simple_bind(&user_dn(username), password).await?;
        match result.rc {
            INVALID_CREDENTIALS | INAPPROPRIATE_AUTHENTICATION => Ok(false),
            _ => Ok(result.success().map(|_| true)?),
        }
    }

    #[instrument(skip(self))]
    pub async fn directory(&self, server: Server) -> Result<Directory> {
        let mut connection = self.connect_as_admin(server).await?;
        let users = connection
            .search(USERS_DN, "(uid=*)", &["uidNumber", "uid", "mail", "cn", "mobile"])
            .await?;
        let groups = connection
            .search(
                GROUPS_DN,
                "(objectClass=posixGroup)",
                &["gidNumber", "cn", "member", "description", "owner"],
            )
            .await?;
        Ok(Directory::new(
            users.iter().filter_map(|entry| parse(entry, parse_user)).collect(),
            groups
                .iter()
                .filter_map(|entry| parse(entry, parse_group))
                .filter(|group| !IGNORED_GROUPS.contains(&group.name.as_str()))
                .collect(),
        ))
    }

    #[instrument(skip_all)]
    pub async fn create_user(&self, user: NewUser<'_>) -> Result<UserWrite> {
        let _guard = self.user_write.lock().await;
        let mut connection = self.connect_as_admin(Server::Master).await?;

        let filter = format!("(uid={})", ldap_escape(user.username));
        if !connection.search(USERS_DN, &filter, &["uid"]).await?.is_empty() {
            return Ok(UserWrite::UsernameTaken);
        }
        if !connection.usernames_with_email(user.email).await?.is_empty() {
            return Ok(UserWrite::EmailTaken);
        }

        let id = connection.next_user_id().await?;
        let full_name = format!("{} {}", user.first_name, user.last_name);
        let mut attributes = vec![
            ("cn", full_name.clone()),
            ("displayName", full_name),
            ("mail", user.email.into()),
            ("gecos", "System User".into()),
            ("gidNumber", "513".into()), // brukere
            ("givenName", user.first_name.into()),
            ("homeDirectory", format!("/home/{}", user.username)),
            ("loginShell", "/usr/sbin/nologin".into()),
            ("sambaAcctFlags", "[UX]".into()),
            ("sambaHomePath", format!(r"\\\{}", user.username)),
            ("sambaKickoffTime", "2147483647".into()),
            ("sambaLogoffTime", "2147483647".into()),
            ("sambaLogonTime", "0".into()),
            ("sambaPrimaryGroupSID", format!("{SAMBA_SID_PREFIX}-513")),
            ("sambaProfilePath", format!(r"\\\profiles\{}", user.username)),
            ("sambaPwdCanChange", "0".into()),
            ("sambaPwdLastSet", "0".into()),
            ("sambaPwdMustChange", "2147483647".into()),
            ("sambaSID", format!("{SAMBA_SID_PREFIX}-{}", id * 2 + 1000)),
            ("sn", user.last_name.into()),
            ("uid", user.username.into()),
            ("uidNumber", id.to_string()),
        ];
        if let Some(phone) = user.phone.filter(|phone| !phone.is_empty()) {
            attributes.push(("mobile", phone.into()));
        }
        if let Some(hash) = user.password_hash {
            attributes.push(("userPassword", hash.into()));
        }
        let object_classes = [
            "top",
            "person",
            "organizationalPerson",
            "posixAccount",
            "shadowAccount",
            "inetOrgPerson",
            "sambaSamAccount",
        ];

        let attributes = attributes
            .into_iter()
            .map(|(name, value)| (name.to_owned(), HashSet::from([value])))
            .chain([("objectClass".to_owned(), object_classes.map(String::from).into())])
            .collect();
        connection.0.add(&user_dn(user.username), attributes).await?.success()?;
        Ok(UserWrite::Done)
    }

    #[instrument(skip_all)]
    pub async fn modify_user(&self, username: &str, changes: UserChanges<'_>) -> Result<UserWrite> {
        let _guard = self.user_write.lock().await;
        let mut connection = self.connect_as_admin(Server::Master).await?;

        // Replacing an attribute with no values removes it, if it is there.
        let replace = |name, value: Option<&str>| {
            Mod::Replace(String::from(name), value.map(String::from).into_iter().collect())
        };
        let mut mods = Vec::new();

        if changes.first_name.is_some() || changes.last_name.is_some() {
            let filter = format!("(uid={})", ldap_escape(username));
            let entries = connection.search(USERS_DN, &filter, &["givenName", "sn"]).await?;
            let entry = entries.first().context("user no longer exists")?;
            let first_name = changes.first_name.or(first(entry, "givenName"));
            let last_name = changes.last_name.or(first(entry, "sn"));
            let full_name = [first_name, last_name].into_iter().flatten().collect::<Vec<_>>();
            let full_name = full_name.join(" ");
            mods.extend(changes.first_name.map(|name| replace("givenName", Some(name))));
            mods.extend(changes.last_name.map(|name| replace("sn", Some(name))));
            mods.push(replace("cn", Some(&full_name)));
            mods.push(replace("displayName", Some(&full_name)));
        }
        if let Some(email) = changes.email {
            let taken_by = connection.usernames_with_email(email).await?;
            if taken_by.iter().any(|other| other != username) {
                return Ok(UserWrite::EmailTaken);
            }
            mods.push(replace("mail", Some(email)));
        }
        if let Some(phone) = changes.phone {
            mods.push(replace("mobile", phone.filter(|phone| !phone.is_empty())));
        }
        if let Some(hash) = changes.password_hash {
            mods.push(replace("userPassword", hash));
            // These hold the old password.
            mods.push(replace("sambaLMPassword", None));
            mods.push(replace("sambaNTPassword", None));
        }

        if !mods.is_empty() {
            connection.0.modify(&user_dn(username), mods).await?.success()?;
        }
        Ok(UserWrite::Done)
    }

    #[instrument(skip(self))]
    pub async fn change_group(
        &self,
        group: &str,
        role: Role,
        change: Change,
        target: &Ref,
    ) -> Result<()> {
        let attribute = match role {
            Role::Member => "member",
            Role::Owner => "owner",
        };
        let target = HashSet::from([match target {
            Ref::User(username) => user_dn(username),
            Ref::Group(name) => group_dn(name),
        }]);
        let (modification, already_done) = match change {
            Change::Add => (Mod::Add(attribute.into(), target), ATTRIBUTE_OR_VALUE_EXISTS),
            Change::Remove => (Mod::Delete(attribute.into(), target), NO_SUCH_ATTRIBUTE),
        };

        let mut connection = self.connect_as_admin(Server::Master).await?;
        let result = connection.0.modify(&group_dn(group), vec![modification]).await?;
        if result.rc != already_done {
            result.success()?;
        }
        Ok(())
    }

    async fn connect(&self, server: Server) -> Result<Connection> {
        let url = match server {
            Server::Any => &self.config.url,
            Server::Master => &self.config.master_url,
        };
        let settings = LdapConnSettings::new()
            .set_starttls(true)
            .set_config(Arc::clone(&self.tls))
            .set_conn_timeout(CONNECT_TIMEOUT);
        let (driver, ldap) = LdapConnAsync::with_settings(settings, url)
            .await
            .with_context(|| format!("connecting to {url}"))?;
        ldap3::drive!(driver);
        Ok(Connection(ldap))
    }

    async fn connect_as_admin(&self, server: Server) -> Result<Connection> {
        let mut connection = self.connect(server).await?;
        let bind = connection.0.simple_bind(ADMIN_DN, &self.config.admin_password);
        bind.await?.success().context("binding as LDAP admin")?;
        Ok(connection)
    }
}

struct Connection(ldap3::Ldap);

impl Connection {
    async fn search(
        &mut self,
        base: &str,
        filter: &str,
        attributes: &[&str],
    ) -> Result<Vec<SearchEntry>> {
        let search = self.0.search(base, Scope::OneLevel, filter, attributes);
        let (entries, _) = search.await?.success()?;
        // SearchEntry::construct panics on referrals.
        let entries = entries.into_iter().filter(|entry| !entry.is_ref());
        Ok(entries.map(SearchEntry::construct).collect())
    }

    async fn usernames_with_email(&mut self, email: &str) -> Result<Vec<String>> {
        let filter = format!("(mail={})", ldap_escape(email));
        let entries = self.search(USERS_DN, &filter, &["uid"]).await?;
        Ok(entries.iter().filter_map(|entry| first(entry, "uid")).map(String::from).collect())
    }

    async fn next_user_id(&mut self) -> Result<u32> {
        let entries = self.search(USERS_DN, "(objectClass=posixAccount)", &["uidNumber"]).await?;
        let ids = entries.iter().filter_map(|entry| first(entry, "uidNumber")?.parse().ok());
        Ok(ids.filter(|id| *id < 60_000).max().unwrap_or(9_999) + 1)
    }
}

fn user_dn(username: &str) -> String {
    format!("uid={},{USERS_DN}", dn_escape(username))
}

fn group_dn(name: &str) -> String {
    format!("cn={},{GROUPS_DN}", dn_escape(name))
}

fn parse<T>(entry: &SearchEntry, parser: impl Fn(&SearchEntry) -> Option<T>) -> Option<T> {
    let parsed = parser(entry);
    if parsed.is_none() {
        warn!(dn = entry.dn, "Skipped an LDAP entry without a valid name and ID");
    }
    parsed
}

fn parse_user(entry: &SearchEntry) -> Option<User> {
    let owned = |name| first(entry, name).map(String::from);
    Some(User {
        id: first(entry, "uidNumber")?.parse().ok()?,
        username: owned("uid")?,
        email: owned("mail"),
        realname: owned("cn"),
        phone: owned("mobile"),
    })
}

fn parse_group(entry: &SearchEntry) -> Option<Group> {
    let refs = |name| {
        let values = entry.attrs.get(name).into_iter().flatten();
        values.filter_map(|dn| parse_ref(dn)).collect()
    };
    Some(Group {
        id: first(entry, "gidNumber")?.parse().ok()?,
        name: first(entry, "cn")?.into(),
        description: first(entry, "description").map(String::from),
        members: refs("member"),
        owners: refs("owner"),
    })
}

fn first<'a>(entry: &'a SearchEntry, attribute: &str) -> Option<&'a str> {
    entry.attrs.get(attribute)?.first().map(String::as_str)
}

fn parse_ref(dn: &str) -> Option<Ref> {
    let (rdn, make_ref): (_, fn(String) -> Ref) = if let Some(rdn) = dn.strip_suffix(USERS_DN) {
        (rdn, Ref::User)
    } else {
        (dn.strip_suffix(GROUPS_DN)?, Ref::Group)
    };
    let (_, name) = rdn.strip_suffix(',')?.split_once('=')?;
    dn_unescape(name).map(make_ref)
}

/// Undoes both forms of escaping in RFC 4514: `\,` and `\2C`.
fn dn_unescape(value: &str) -> Option<String> {
    let mut bytes = value.bytes();
    let mut unescaped = Vec::new();
    while let Some(byte) = bytes.next() {
        unescaped.push(match byte {
            b'\\' => {
                let escaped = bytes.next()?;
                if escaped.is_ascii_hexdigit() {
                    let pair = [escaped, bytes.next()?];
                    u8::from_str_radix(str::from_utf8(&pair).ok()?, 16).ok()?
                } else {
                    escaped
                }
            }
            // Not a direct child of the users or groups.
            b',' => return None,
            _ => byte,
        });
    }
    String::from_utf8(unescaped).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_references() {
        let user = |name: &str| Some(Ref::User(name.into()));
        let group = |name: &str| Some(Ref::Group(name.into()));
        assert_eq!(parse_ref("uid=alice,ou=Users,dc=foreningenbs,dc=no"), user("alice"));
        assert_eq!(parse_ref("cn=a b,ou=Groups,dc=foreningenbs,dc=no"), group("a b"));
        assert_eq!(
            parse_ref(r"cn=a\, b\2C \C3\A6=,ou=Groups,dc=foreningenbs,dc=no"),
            group("a, b, æ=")
        );
        assert_eq!(parse_ref("cn=x,ou=Other,dc=foreningenbs,dc=no"), None);
        assert_eq!(parse_ref("uid=x,ou=Sub,ou=Users,dc=foreningenbs,dc=no"), None);
        assert_eq!(parse_ref("ou=Users,dc=foreningenbs,dc=no"), None);
    }

    #[test]
    fn escaped_names_survive_a_round_trip() {
        for name in ["æøå, + \"x\" <y>;", "#start", " spaces ", "back\\slash", "a=b"] {
            assert_eq!(parse_ref(&group_dn(name)), Some(Ref::Group(name.into())));
        }
    }
}
