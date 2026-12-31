use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};

pub struct User {
    pub id: u32,
    pub username: String,
    pub email: Option<String>,
    pub realname: Option<String>,
    pub phone: Option<String>,
}

pub struct Group {
    pub id: u32,
    pub name: String,
    pub description: Option<String>,
    pub members: Vec<Ref>,
    pub owners: Vec<Ref>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ref {
    User(String),
    Group(String),
}

/// Something related to a user or group, and the groups that relation comes through.
pub type Relations = IndexMap<String, Vec<String>>;

static NO_RELATIONS: LazyLock<Relations> = LazyLock::new(Relations::new);

/// All users and groups, with nested memberships resolved.
pub struct Directory {
    /// Sorted by real name.
    pub users: IndexMap<String, User>,
    /// Sorted by name.
    pub groups: IndexMap<String, Group>,
    group_members: IndexMap<String, Relations>,
    user_groups: IndexMap<String, Relations>,
    user_owns: IndexMap<String, Relations>,
}

impl Directory {
    pub fn new(mut users: Vec<User>, mut groups: Vec<Group>) -> Self {
        users.sort_by(|a, b| a.realname.cmp(&b.realname));
        groups.sort_by(|a, b| a.name.cmp(&b.name));
        let users: IndexMap<_, _> = users.into_iter().map(|u| (u.username.clone(), u)).collect();
        let groups: IndexMap<_, _> = groups.into_iter().map(|g| (g.name.clone(), g)).collect();

        let mut group_members = IndexMap::new();
        for group in groups.values() {
            let mut members = members_of(group, &groups);
            members.sort_by_cached_key(|username, _| {
                let realname = users.get(username).and_then(|user| user.realname.clone());
                realname.unwrap_or_else(|| username.clone())
            });
            group_members.insert(group.name.clone(), members);
        }

        let mut user_groups: IndexMap<String, Relations> = IndexMap::new();
        for (group, members) in &group_members {
            for (username, via) in members {
                let groups = user_groups.entry(username.clone()).or_default();
                groups.insert(group.clone(), via.clone());
            }
        }

        let mut user_owns: IndexMap<String, Relations> = IndexMap::new();
        let mut add_owner = |username: &String, group: &Group, via: &String| {
            let owns = user_owns.entry(username.clone()).or_default();
            owns.entry(group.name.clone()).or_default().push(via.clone());
        };
        for group in groups.values() {
            for owner in &group.owners {
                match owner {
                    Ref::User(username) => add_owner(username, group, &group.name),
                    Ref::Group(name) => {
                        for username in group_members.get(name).unwrap_or(&NO_RELATIONS).keys() {
                            add_owner(username, group, name);
                        }
                    }
                }
            }
        }

        Self { users, groups, group_members, user_groups, user_owns }
    }

    /// Users in the group, including through nested groups. May include deleted users.
    pub fn members(&self, group: &str) -> &Relations {
        self.group_members.get(group).unwrap_or(&NO_RELATIONS)
    }

    pub fn groups_of(&self, username: &str) -> &Relations {
        self.user_groups.get(username).unwrap_or(&NO_RELATIONS)
    }

    pub fn groups_owned_by(&self, username: &str) -> &Relations {
        self.user_owns.get(username).unwrap_or(&NO_RELATIONS)
    }

    pub fn groups_owned_by_group(&self, name: &str) -> impl Iterator<Item = &str> {
        let owner = Ref::Group(name.into());
        let owned = self.groups.values().filter(move |group| group.owners.contains(&owner));
        owned.map(|group| group.name.as_str())
    }
}

fn members_of(group: &Group, groups: &IndexMap<String, Group>) -> Relations {
    let mut members = Relations::new();
    for member in &group.members {
        match member {
            Ref::User(username) => {
                members.entry(username.clone()).or_default().push(group.name.clone());
            }
            Ref::Group(name) => {
                let mut nested = IndexSet::new();
                // The group itself is marked as visited, since groups can contain each other.
                collect_users(name, groups, &mut IndexSet::from([&group.name]), &mut nested);
                for username in nested {
                    members.entry(username.clone()).or_default().push(name.clone());
                }
            }
        }
    }
    members
}

fn collect_users<'a>(
    name: &'a String,
    groups: &'a IndexMap<String, Group>,
    visited: &mut IndexSet<&'a String>,
    users: &mut IndexSet<&'a String>,
) {
    let Some(group) = groups.get(name) else { return };
    if !visited.insert(name) {
        return;
    }
    for member in &group.members {
        match member {
            Ref::User(username) => {
                users.insert(username);
            }
            Ref::Group(name) => collect_users(name, groups, visited, users),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(username: &str, realname: &str) -> User {
        User {
            id: 1,
            username: username.into(),
            email: None,
            realname: Some(realname.into()),
            phone: None,
        }
    }

    fn group(name: &str, members: &[Ref], owners: &[Ref]) -> Group {
        Group {
            id: 1,
            name: name.into(),
            description: None,
            members: members.to_vec(),
            owners: owners.to_vec(),
        }
    }

    fn u(name: &str) -> Ref {
        Ref::User(name.into())
    }

    fn g(name: &str) -> Ref {
        Ref::Group(name.into())
    }

    fn relations(expected: &[(&str, &[&str])]) -> Relations {
        let owned = |via: &&[&str]| via.iter().map(ToString::to_string).collect();
        expected.iter().map(|(name, via)| (name.to_string(), owned(via))).collect()
    }

    #[test]
    fn nested_members_name_the_direct_child_they_come_through() {
        let directory = Directory::new(
            vec![user("a", "A"), user("b", "B")],
            vec![
                group("top", &[u("a"), g("middle")], &[]),
                group("middle", &[g("bottom")], &[]),
                group("bottom", &[u("a"), u("b")], &[]),
            ],
        );
        assert_eq!(
            directory.members("top"),
            &relations(&[("a", &["top", "middle"]), ("b", &["middle"])])
        );
        assert_eq!(
            directory.groups_of("b"),
            &relations(&[("bottom", &["bottom"]), ("middle", &["bottom"]), ("top", &["middle"])])
        );
    }

    #[test]
    fn groups_containing_each_other_both_get_all_members() {
        let directory = Directory::new(
            vec![user("a", "A"), user("b", "B")],
            vec![group("x", &[u("a"), g("y")], &[]), group("y", &[u("b"), g("x")], &[])],
        );
        assert_eq!(directory.members("x"), &relations(&[("a", &["x"]), ("b", &["y"])]));
        assert_eq!(directory.members("y"), &relations(&[("a", &["x"]), ("b", &["y"])]));
    }

    #[test]
    fn owners_can_be_users_and_groups() {
        let directory = Directory::new(
            vec![user("a", "A")],
            vec![
                group("owned", &[], &[u("a"), g("admins"), g("missing")]),
                group("admins", &[u("a")], &[]),
            ],
        );
        assert_eq!(directory.groups_owned_by("a"), &relations(&[("owned", &["owned", "admins"])]));
    }
}
