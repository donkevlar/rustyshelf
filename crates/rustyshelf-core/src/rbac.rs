use crate::models::{User, UserType};

/// Lightweight item metadata needed to evaluate RBAC access rules.
pub struct AccessCheckItem<'a> {
    pub library_id: &'a str,
    pub explicit: bool,
    pub tags: &'a [String],
}

impl User {
    pub fn is_root(&self) -> bool {
        self.user_type == UserType::Root
    }

    pub fn is_admin_or_up(&self) -> bool {
        matches!(self.user_type, UserType::Root | UserType::Admin)
    }

    pub fn is_guest(&self) -> bool {
        self.user_type == UserType::Guest
    }

    pub fn can_update(&self) -> bool {
        self.is_admin_or_up() || self.permissions.update
    }

    pub fn can_delete(&self) -> bool {
        self.is_admin_or_up() || self.permissions.delete
    }

    pub fn can_download(&self) -> bool {
        self.is_admin_or_up() || self.permissions.download
    }

    pub fn can_upload(&self) -> bool {
        self.is_admin_or_up() || self.permissions.upload
    }

    pub fn can_access_library(&self, library_id: &str) -> bool {
        if self.is_admin_or_up() || self.permissions.access_all_libraries {
            return true;
        }
        self.permissions
            .libraries_accessible
            .iter()
            .any(|id| id == library_id)
    }

    pub fn can_access_explicit_content(&self) -> bool {
        self.is_admin_or_up() || self.permissions.access_explicit_content
    }

    /// Check whether this user is allowed to view/download/rate a specific library item.
    pub fn can_access_library_item(&self, item: &AccessCheckItem<'_>) -> bool {
        if !self.can_access_library(item.library_id) {
            return false;
        }
        if item.explicit && !self.can_access_explicit_content() {
            return false;
        }
        if !self.is_admin_or_up() && !self.permissions.access_all_tags {
            let selected = &self.permissions.item_tags_selected;
            if self.permissions.selected_tags_not_accessible {
                // Deny-list mode: forbid if item has ANY tag in selected
                if item.tags.iter().any(|t| selected.iter().any(|s| s == t)) {
                    return false;
                }
            } else {
                // Allow-list mode: allow only if item has AT LEAST ONE tag in selected
                if !item.tags.iter().any(|t| selected.iter().any(|s| s == t)) {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::UserPermissions;
    use serde_json::json;

    fn make_user(user_type: UserType, permissions: UserPermissions) -> User {
        User {
            id: "u1".into(),
            username: "tester".into(),
            email: None,
            pash: None,
            user_type,
            token: None,
            is_active: true,
            is_locked: false,
            last_seen: None,
            created_at: 0,
            permissions,
            bookmarks: vec![],
            extra_data: json!({}),
        }
    }

    #[test]
    fn enforces_explicit_and_tag_restrictions() {
        let perms = UserPermissions {
            access_all_libraries: false,
            libraries_accessible: vec!["lib-1".into()],
            access_explicit_content: false,
            access_all_tags: false,
            selected_tags_not_accessible: true,
            item_tags_selected: vec!["restricted".into()],
            ..Default::default()
        };
        let user = make_user(UserType::User, perms);

        assert!(user.can_access_library_item(&AccessCheckItem {
            library_id: "lib-1",
            explicit: false,
            tags: &["sci-fi".into()],
        }));
        assert!(!user.can_access_library_item(&AccessCheckItem {
            library_id: "lib-2",
            explicit: false,
            tags: &[],
        }));
        assert!(!user.can_access_library_item(&AccessCheckItem {
            library_id: "lib-1",
            explicit: true,
            tags: &[],
        }));
        assert!(!user.can_access_library_item(&AccessCheckItem {
            library_id: "lib-1",
            explicit: false,
            tags: &["restricted".into()],
        }));
    }

    #[test]
    fn admin_bypasses_library_and_tag_restrictions() {
        let perms = UserPermissions {
            access_all_libraries: false,
            access_explicit_content: false,
            access_all_tags: false,
            ..Default::default()
        };
        let admin = make_user(UserType::Admin, perms);
        assert!(admin.can_access_library_item(&AccessCheckItem {
            library_id: "any-lib",
            explicit: true,
            tags: &["restricted".into()],
        }));
    }
}
