// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The OSLC-CM vocabulary: the standard-state mapping, the six derived
//! state predicates, and the standard-class mapping of the issue types.
//!
//! nask stores one lifecycle field (`status`); the standard's
//! `oslc_cm:State` enum and its six boolean state predicates are both
//! *derived* from it — this module is the single table behind both, and
//! behind the type-class mapping.
//!
//! # The state mapping
//!
//! nask's statuses are a declared extension of the standard's
//! `oslc_cm:State` individuals: each status either refines a standard
//! state ([`IssueStatus::oslc_state`]) or is a pure extension with no
//! standard super-state. `oslc_cm:Verified` has no nask counterpart; a
//! later pass must not force one.
//!
//! # The predicates
//!
//! [`StatePredicates`] expresses the same table as the standard's six
//! orthogonal booleans (`oslc_cm:closed`, `inProgress`, `fixed`,
//! `reviewed`, `verified`, `approved`). A predicate is true exactly when
//! the issue's status maps to that standard state or one of its
//! refinements, which satisfies the standard's own constraint
//! (`inProgress` true implies `fixed` and `closed` false) for every
//! status by construction. The predicates are computed at read/query
//! time and are never stored.
//!
//! # The type classes
//!
//! A resource's kind is its `rdf:type` (a class); the standard has no
//! type or category vocabulary beyond its class set. Each built-in nask
//! type either carries one of the standard's `ChangeRequest` subclasses
//! ([`type_class`]) or is a declared extension: the standard has no
//! container class for `epic` and no leaf class for `sub-issue`, and a
//! vault-declared custom type is an extension by the same rule.
//! `oslc_cm:ReviewTask` and `oslc_cm:ChangeNotice` have no nask type —
//! nask expresses review as a state, not a type — and are recorded, not
//! forced. The class is derived from the type name at read time and is
//! never stored.

use std::fmt;

use crate::issue::IssueStatus;

/// One individual of the standard's `oslc_cm:State` enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OslcState {
    /// `oslc_cm:Closed` — "Completely done, no further fixes or fix
    /// verification is needed."
    Closed,
    /// `oslc_cm:Inprogress` — "Active work is occurring."
    Inprogress,
    /// `oslc_cm:Fixed` — "The issue is resolved or fixed but the
    /// resolution or fix has not yet been verified."
    Fixed,
    /// `oslc_cm:Approved` — "The resolution or fix is approved and can be
    /// delivered."
    Approved,
    /// `oslc_cm:Reviewed` — "The resolution or fix has been reviewed."
    Reviewed,
    /// `oslc_cm:Verified` — "The resolution or the fix is verified."
    /// No nask status maps here; declared so the standard's whole set is
    /// represented.
    Verified,
}

impl OslcState {
    /// Every standard individual, in the standard's listing order.
    pub const ALL: [Self; 6] = [
        Self::Closed,
        Self::Inprogress,
        Self::Fixed,
        Self::Approved,
        Self::Reviewed,
        Self::Verified,
    ];

    /// The individual's local name (`Closed`, `Inprogress`, …), exactly
    /// as the standard spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "Closed",
            Self::Inprogress => "Inprogress",
            Self::Fixed => "Fixed",
            Self::Approved => "Approved",
            Self::Reviewed => "Reviewed",
            Self::Verified => "Verified",
        }
    }
}

impl fmt::Display for OslcState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One of the standard's six boolean state predicates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatePredicate {
    /// `oslc_cm:closed`.
    Closed,
    /// `oslc_cm:inProgress`.
    InProgress,
    /// `oslc_cm:fixed`.
    Fixed,
    /// `oslc_cm:reviewed`.
    Reviewed,
    /// `oslc_cm:verified`.
    Verified,
    /// `oslc_cm:approved`.
    Approved,
}

impl StatePredicate {
    /// Every predicate, in the standard's listing order.
    pub const ALL: [Self; 6] = [
        Self::Closed,
        Self::InProgress,
        Self::Fixed,
        Self::Reviewed,
        Self::Verified,
        Self::Approved,
    ];

    /// The predicate's wire name — the standard's local property name
    /// (`closed`, `inProgress`, …).
    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::InProgress => "inProgress",
            Self::Fixed => "fixed",
            Self::Reviewed => "reviewed",
            Self::Verified => "verified",
            Self::Approved => "approved",
        }
    }

    /// The predicate a wire name names, when it names one.
    #[must_use]
    pub fn from_wire(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|predicate| predicate.wire_name() == name)
    }

    /// Whether the predicate holds for `status`.
    #[must_use]
    pub const fn holds(self, status: IssueStatus) -> bool {
        StatePredicates::from_status(status).get(self)
    }
}

/// The standard's six boolean state predicates, derived from a status.
// The six booleans are the standard's own representation — independent,
// orthogonal predicates, each meaningful on its own; folding them into an
// enum would lose the standard's shape.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the standard defines six orthogonal boolean state predicates, not a state"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatePredicates {
    /// `oslc_cm:closed`.
    pub closed: bool,
    /// `oslc_cm:inProgress`.
    pub in_progress: bool,
    /// `oslc_cm:fixed`.
    pub fixed: bool,
    /// `oslc_cm:reviewed`.
    pub reviewed: bool,
    /// `oslc_cm:verified`.
    pub verified: bool,
    /// `oslc_cm:approved`.
    pub approved: bool,
}

impl StatePredicates {
    /// Derive the six predicates from a status through the declared
    /// mapping: each predicate is true exactly when the status maps to
    /// that standard state (or one of its refinements).
    #[must_use]
    pub const fn from_status(status: IssueStatus) -> Self {
        let state = status.oslc_state();
        Self {
            closed: matches!(state, Some(OslcState::Closed)),
            in_progress: matches!(state, Some(OslcState::Inprogress)),
            fixed: matches!(state, Some(OslcState::Fixed)),
            reviewed: matches!(state, Some(OslcState::Reviewed)),
            // No nask status maps to Verified; the arm keeps the
            // derivation total over the standard's set.
            verified: matches!(state, Some(OslcState::Verified)),
            approved: matches!(state, Some(OslcState::Approved)),
        }
    }

    /// One predicate's value.
    #[must_use]
    pub const fn get(self, predicate: StatePredicate) -> bool {
        match predicate {
            StatePredicate::Closed => self.closed,
            StatePredicate::InProgress => self.in_progress,
            StatePredicate::Fixed => self.fixed,
            StatePredicate::Reviewed => self.reviewed,
            StatePredicate::Verified => self.verified,
            StatePredicate::Approved => self.approved,
        }
    }
}

impl IssueStatus {
    /// The standard `oslc_cm:State` individual this status refines;
    /// `None` for a pure extension with no standard super-state.
    #[must_use]
    pub const fn oslc_state(self) -> Option<OslcState> {
        match self {
            Self::InProgress => Some(OslcState::Inprogress),
            Self::Fix => Some(OslcState::Fixed),
            Self::Integrate => Some(OslcState::Approved),
            Self::Closed => Some(OslcState::Closed),
            Self::Review | Self::NeedsChanges | Self::ReReview => Some(OslcState::Reviewed),
            Self::Open | Self::Blocked | Self::Deferred => None,
        }
    }

    /// The standard's six boolean state predicates, derived from this
    /// status (never stored).
    #[must_use]
    pub const fn state_predicates(self) -> StatePredicates {
        StatePredicates::from_status(self)
    }
}

/// One of the standard's `ChangeRequest` subclasses that a nask issue
/// type maps onto — the resource's kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OslcTypeClass {
    /// `oslc_cm:Defect` — "A software or product defect."
    Defect,
    /// `oslc_cm:Enhancement` — "A request for new functionality."
    Enhancement,
    /// `oslc_cm:Task` — "An executable and trackable activity."
    Task,
}

impl OslcTypeClass {
    /// Every class nask maps onto, in the standard's listing order. The
    /// standard's other `ChangeRequest` subclasses (`ReviewTask`,
    /// `ChangeNotice`) have no nask type and are deliberately absent.
    pub const ALL: [Self; 3] = [Self::Defect, Self::Enhancement, Self::Task];

    /// The class's local name (`Defect`, `Enhancement`, `Task`), exactly
    /// as the standard spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Defect => "Defect",
            Self::Enhancement => "Enhancement",
            Self::Task => "Task",
        }
    }
}

impl fmt::Display for OslcTypeClass {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The standard class each built-in nask type carries; `None` is a
/// declared extension (the standard has no container or leaf class).
pub const BUILT_IN_TYPE_CLASSES: &[(&str, Option<OslcTypeClass>)] = &[
    ("task", Some(OslcTypeClass::Task)),
    ("bug", Some(OslcTypeClass::Defect)),
    ("feature", Some(OslcTypeClass::Enhancement)),
    ("sub-issue", None),
    ("epic", None),
];

/// The standard class a nask type name carries — the resource's kind;
/// `None` for a type with no standard class, a declared extension (the
/// built-in `epic` and `sub-issue`, and every vault-declared custom
/// type).
///
/// The class is derived from the type name and is never stored.
#[must_use]
pub fn type_class(type_name: &str) -> Option<OslcTypeClass> {
    BUILT_IN_TYPE_CLASSES
        .iter()
        .find(|(name, _)| *name == type_name)
        .and_then(|(_, class)| *class)
}
