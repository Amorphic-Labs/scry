//! Reads and writes of people: a person is an id and a name, and each identity (an email, a host,
//! an account or a `scry.person`) names one person; an account marked shared names none. Emails are
//! personal data, so nothing here logs a row.

use std::fmt;

use scry_query::{CompiledQuery, Param, ParamValue, Statement};
use scry_schema::{HostId, IdentityKind, Person, PersonId};
use serde::Deserialize;

/// An identifier that names a person, as a `person_identities` row holds it: its kind and its
/// value. Displays as the stored value, a host as its id's canonical text.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(
    tag = "identity_kind",
    content = "identity",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Identity {
    /// An email a harness's OTel records carry.
    Email(String),
    /// A scry agent's host id.
    Host(HostId),
    /// An account id a harness's OTel records carry.
    Account(String),
    /// The `scry.person` a record's sender names, which `[agent] person` sets.
    ScryPerson(String),
}

impl Identity {
    /// Which kind of identifier it is.
    pub const fn kind(&self) -> IdentityKind {
        match self {
            Self::Email(_) => IdentityKind::Email,
            Self::Host(_) => IdentityKind::Host,
            Self::Account(_) => IdentityKind::Account,
            Self::ScryPerson(_) => IdentityKind::ScryPerson,
        }
    }
}

impl fmt::Display for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Email(text) | Self::Account(text) | Self::ScryPerson(text) => f.write_str(text),
            Self::Host(host) => host.fmt(f),
        }
    }
}

/// A person as `people` stores them, with the identities that name them.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonRow {
    /// The id `person_identities` and the usage metrics' `person_id` dimension carry.
    pub person_id: PersonId,
    /// Their display name.
    pub name: Person,
    /// Their identities, by kind then value.
    pub identities: Vec<Identity>,
}

/// An account marked shared, which names no person.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedAccountRow {
    /// The account id.
    pub account: String,
}

// One statement reads a person and their identities, so both come from one snapshot.
const PERSON_SQL: &str = "SELECT person_id, name, \
    (SELECT coalesce(jsonb_agg(jsonb_build_object('identity_kind', held.identity_kind, \
            'identity', held.identity) ORDER BY held.identity_kind, held.identity), '[]') \
        FROM person_identities AS held WHERE held.person_id = people.person_id) AS identities \
    FROM people";

/// The tenant's people, by name.
pub fn list_people() -> CompiledQuery<PersonRow> {
    CompiledQuery::new(format!("{PERSON_SQL} ORDER BY name, person_id"), Vec::new())
}

/// The person `person_id`, or no row.
pub fn get_person(person_id: PersonId) -> CompiledQuery<PersonRow> {
    CompiledQuery::new(
        format!("{PERSON_SQL} WHERE person_id = $1::uuid"),
        vec![person_param(person_id)],
    )
}

/// The tenant's shared accounts, sorted.
pub fn list_shared_accounts() -> CompiledQuery<SharedAccountRow> {
    CompiledQuery::new(
        format!(
            "SELECT identity AS account FROM person_identities \
             WHERE identity_kind = '{account}' AND person_id IS NULL ORDER BY identity",
            account = IdentityKind::Account,
        ),
        Vec::new(),
    )
}

/// Adds the person `person_id` named `name`, and moves `identities` to them from whoever they
/// named, a shared account included.
pub fn add_person(person_id: PersonId, name: &Person, identities: &[Identity]) -> Statement {
    let [kinds, values] = identity_params(identities);
    Statement::new(
        "WITH added AS (INSERT INTO people (tenant_id, person_id, name) \
             VALUES (current_setting('scry.tenant')::uuid, $1::uuid, $2) \
             RETURNING tenant_id, person_id) \
         INSERT INTO person_identities (tenant_id, identity_kind, identity, person_id) \
         SELECT added.tenant_id, listed.identity_kind, listed.identity, added.person_id \
         FROM added, unnest($3::text[], $4::text[]) AS listed (identity_kind, identity) \
         ON CONFLICT (tenant_id, identity_kind, identity) DO UPDATE \
         SET person_id = EXCLUDED.person_id, updated_at = now()",
        vec![person_param(person_id), name_param(name), kinds, values],
    )
}

/// Renames `person_id` to `name` and makes `identities` exactly theirs: two statements to run in
/// order in one transaction, the first of which returns their row, none when no such person
/// exists, and locks it.
///
/// An identity they held and `identities` leaves out is removed, and one another person held
/// moves to them, which is how two spellings of a person merge. Two replacements of one person run
/// one after the other, so they end with exactly one replacement's identities.
pub fn put_person(person_id: PersonId, name: &Person, identities: &[Identity]) -> [Statement; 2] {
    let [kinds, values] = identity_params(identities);
    // A statement reads the rows committed when it started, so the replacement starts only once
    // the lock is held and reads a concurrent replacement's identities.
    let locked = Statement::new(
        "SELECT 1 FROM people WHERE person_id = $1::uuid FOR UPDATE",
        vec![person_param(person_id)],
    );
    let replaced = Statement::new(
        "WITH named AS (UPDATE people SET name = $2, updated_at = now() \
             WHERE person_id = $1::uuid RETURNING tenant_id, person_id), \
         listed AS (SELECT * FROM unnest($3::text[], $4::text[]) AS listed (identity_kind, identity)), \
         dropped AS (DELETE FROM person_identities AS held USING named \
             WHERE held.person_id = named.person_id \
             AND (held.identity_kind, held.identity) NOT IN (SELECT * FROM listed)) \
         INSERT INTO person_identities (tenant_id, identity_kind, identity, person_id) \
         SELECT named.tenant_id, listed.identity_kind, listed.identity, named.person_id \
         FROM named, listed \
         ON CONFLICT (tenant_id, identity_kind, identity) DO UPDATE \
         SET person_id = EXCLUDED.person_id, updated_at = now()",
        vec![person_param(person_id), name_param(name), kinds, values],
    );
    [locked, replaced]
}

/// Removes `person_id` and every identity that names them.
pub fn delete_person(person_id: PersonId) -> Statement {
    Statement::new(
        "DELETE FROM people WHERE person_id = $1::uuid",
        vec![person_param(person_id)],
    )
}

/// Makes `accounts` exactly the shared accounts: each names no person, so its calls take another
/// identity's person, and a shared account `accounts` leaves out is removed.
pub fn put_shared_accounts(accounts: &[String]) -> Statement {
    Statement::new(
        format!(
            "WITH listed AS (SELECT unnest($1::text[]) AS identity), \
             unshared AS (DELETE FROM person_identities \
                 WHERE identity_kind = '{account}' AND person_id IS NULL \
                 AND identity NOT IN (SELECT identity FROM listed)) \
             INSERT INTO person_identities (tenant_id, identity_kind, identity, person_id) \
             SELECT current_setting('scry.tenant')::uuid, '{account}', identity, NULL FROM listed \
             ON CONFLICT (tenant_id, identity_kind, identity) DO UPDATE \
             SET person_id = NULL, updated_at = now()",
            account = IdentityKind::Account,
        ),
        vec![Param::new(
            "accounts",
            ParamValue::TextList(accounts.into()),
        )],
    )
}

/// Whether [`map_host`] replaces a host's mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostMapping {
    /// Replaces whatever maps the host.
    Replace,
    /// Maps the host only where nothing does yet, and otherwise adds no person either.
    IfUnmapped,
}

impl HostMapping {
    const fn is_replacing(self) -> bool {
        match self {
            Self::Replace => true,
            Self::IfUnmapped => false,
        }
    }
}

/// Maps `host` to the person whose `scry.person` is `name`, adding that person as `new_id` when
/// none is, as `mapping` allows.
pub fn map_host(host: HostId, name: &Person, new_id: PersonId, mapping: HostMapping) -> Statement {
    Statement::new(
        format!(
            "WITH named AS (SELECT person_id FROM person_identities \
                 WHERE identity_kind = '{scry_person}' AND identity = $2), \
             is_free AS (SELECT $4 OR NOT EXISTS (SELECT 1 FROM person_identities \
                 WHERE identity_kind = '{host}' AND identity = $1) AS is_free), \
             added AS (INSERT INTO people (tenant_id, person_id, name) \
                 SELECT current_setting('scry.tenant')::uuid, $3::uuid, $2 FROM is_free \
                 WHERE is_free AND NOT EXISTS (SELECT 1 FROM named) \
                 RETURNING person_id), \
             added_name AS (INSERT INTO person_identities (tenant_id, identity_kind, identity, person_id) \
                 SELECT current_setting('scry.tenant')::uuid, '{scry_person}', $2, person_id FROM added) \
             INSERT INTO person_identities (tenant_id, identity_kind, identity, person_id) \
             SELECT current_setting('scry.tenant')::uuid, '{host}', $1, person_id \
             FROM (SELECT person_id FROM named UNION ALL SELECT person_id FROM added) AS target, is_free \
             WHERE is_free \
             ON CONFLICT (tenant_id, identity_kind, identity) DO UPDATE \
             SET person_id = EXCLUDED.person_id, updated_at = now()",
            scry_person = IdentityKind::ScryPerson,
            host = IdentityKind::Host,
        ),
        vec![
            Param::new("host", ParamValue::Text(host.to_string())),
            name_param(name),
            person_param(new_id),
            Param::new("is_replacing", ParamValue::Bool(mapping.is_replacing())),
        ],
    )
}

fn person_param(person_id: PersonId) -> Param {
    Param::new("person_id", ParamValue::Text(person_id.to_string()))
}

fn name_param(name: &Person) -> Param {
    Param::new("name", ParamValue::Text(name.as_str().to_owned()))
}

/// `identities` as two aligned text arrays, their kinds and their values.
fn identity_params(identities: &[Identity]) -> [Param; 2] {
    [
        Param::new(
            "identity_kinds",
            ParamValue::TextList(
                identities
                    .iter()
                    .map(|identity| identity.kind().as_str().to_owned())
                    .collect(),
            ),
        ),
        Param::new(
            "identities",
            ParamValue::TextList(identities.iter().map(Identity::to_string).collect()),
        ),
    ]
}
