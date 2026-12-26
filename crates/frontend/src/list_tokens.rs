use serde::{Deserialize, Serialize};
use shared::Permission;

/// One capability token this device holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeldToken {
    pub token: String,
    pub permission: Permission,
    pub expires_at: Option<i64>,
    /// The server refused it. Kept so that a list whose links all stopped working is still known
    /// to be one, rather than a list made here that was never registered.
    pub rejected: bool,
}

/// Every token this device holds for one list.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ListTokens(Vec<HeldToken>);

/// A change to one token, made alike to the copy in memory and to the stored one, which other
/// tabs change too.
#[derive(Clone, Debug)]
pub enum TokenChange {
    Add(HeldToken),
    Reject(String),
}

impl ListTokens {
    /// The tokens the server has not refused.
    pub fn usable(&self) -> impl Iterator<Item = &HeldToken> {
        self.0.iter().filter(|t| !t.rejected)
    }

    /// Write beats read, then the later expiry wins. An expired token still counts until the
    /// server refuses it, since this device's clock may be wrong.
    pub fn best(&self) -> Option<&HeldToken> {
        self.usable()
            .max_by_key(|t| (t.permission.can_write(), t.expires_at.unwrap_or(i64::MAX)))
    }

    pub fn can_write(&self) -> bool {
        self.best().is_some_and(|t| t.permission.can_write())
    }

    /// Whether the token in use should have expired by now, going by this device's clock.
    pub fn looks_expired(&self, now: i64) -> bool {
        self.best().and_then(|t| t.expires_at).is_some_and(|at| at <= now)
    }

    pub fn apply(&mut self, change: TokenChange) {
        match change {
            TokenChange::Add(new) => {
                self.0.retain(|t| !t.rejected && t.token != new.token);
                self.0.push(new);
            }
            TokenChange::Reject(token) => {
                for t in self.0.iter_mut().filter(|t| t.token == token) {
                    t.rejected = true;
                }
            }
        }
    }

    /// Take in what another tab stored. A token refused in either copy stays refused.
    pub fn merge(&mut self, other: ListTokens) {
        for theirs in other.0 {
            match self.0.iter_mut().find(|t| t.token == theirs.token) {
                Some(ours) => ours.rejected |= theirs.rejected,
                None => self.0.push(theirs),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(name: &str, permission: Permission, expires_at: Option<i64>) -> HeldToken {
        HeldToken {
            token: name.to_string(),
            permission,
            expires_at,
            rejected: false,
        }
    }

    fn holding(tokens: &[HeldToken]) -> ListTokens {
        let mut held = ListTokens::default();
        for t in tokens {
            held.apply(TokenChange::Add(t.clone()));
        }
        held
    }

    fn best(held: &ListTokens) -> Option<&str> {
        held.best().map(|t| t.token.as_str())
    }

    #[test]
    fn write_beats_read_then_the_later_expiry_wins() {
        let mut held = holding(&[
            token("write-late", Permission::Write, Some(20)),
            token("read", Permission::Read, None),
            token("write", Permission::Write, None),
            token("write-soon", Permission::Write, Some(10)),
        ]);
        for expected in ["write", "write-late", "write-soon"] {
            assert_eq!(best(&held), Some(expected));
            assert!(held.can_write());
            held.apply(TokenChange::Reject(expected.to_string()));
        }
        assert_eq!(best(&held), Some("read"));
        assert!(!held.can_write());
        held.apply(TokenChange::Reject("read".to_string()));
        assert_eq!(best(&held), None);
        assert!(!held.can_write());
    }

    #[test]
    fn opening_a_link_again_keeps_one_copy_and_revives_it() {
        let read = token("read", Permission::Read, None);
        let mut held = holding(&[read.clone(), read.clone()]);
        assert_eq!(held, holding(std::slice::from_ref(&read)));
        held.apply(TokenChange::Reject("read".to_string()));
        held.apply(TokenChange::Add(read.clone()));
        assert_eq!(held, holding(&[read]));
    }

    #[test]
    fn a_new_token_clears_out_refused_ones() {
        let mut held = holding(&[token("old", Permission::Write, Some(1))]);
        held.apply(TokenChange::Reject("old".to_string()));
        let new = token("new", Permission::Read, None);
        held.apply(TokenChange::Add(new.clone()));
        assert_eq!(held, holding(&[new]));
    }

    #[test]
    fn merging_keeps_both_sides_and_every_refusal() {
        let (read, write) = (
            token("read", Permission::Read, None),
            token("write", Permission::Write, None),
        );
        let mut ours = holding(&[read.clone(), write.clone()]);
        ours.apply(TokenChange::Reject("write".to_string()));
        let mut theirs = holding(&[write, token("other", Permission::Read, Some(5))]);
        ours.merge(theirs.clone());
        assert_eq!(best(&ours), Some("read"));
        assert_eq!(ours.usable().count(), 2);

        theirs.apply(TokenChange::Reject("other".to_string()));
        ours.merge(theirs);
        assert_eq!(ours, {
            let mut expected = ours.clone();
            expected.apply(TokenChange::Reject("other".to_string()));
            expected
        });
    }
}
