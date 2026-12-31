//! Port of `object-store/impl/transact_log_handler.cpp`: advances the transaction of a database, and calls its binding
//! context and its notifiers.
//!
//! C++ also has an adapter for key-value observation, which tells a binding context about changes in the objects that it
//! observes. The context of the C API observes no objects, so this is not here.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::rc::Rc;
use std::sync::Arc;

use super::binding_context::BindingContext;
use super::change_info::{TransactLogObserver, TransactionChangeInfo};
use super::collection_notifier::Notifier;
use super::unsupported_schema_change::unsupported_schema_change;
use crate::cxx::OnDrop;
use crate::db::txn::TransactionRef;
use crate::db::VersionId;
use crate::error::Error;
use crate::transact_log::parser::{parse_transact_log, BlockStream, InstructionHandler};
use crate::transaction::{Stage, Transaction};

/// `Coordinator::package_notifiers`: removes the notifiers that have nothing to deliver for this version or a later
/// one. The transaction has that version, unless no notifiers are left.
pub(super) type Package<'a> = &'a dyn Fn(&mut Vec<Arc<Notifier>>, u64) -> Result<Option<TransactionRef>, Error>;

/// `NotifierPackage`: the notifiers to call when a database has advanced.
#[derive(Default)]
pub(super) struct NotifierPackage<'a> {
    pub(super) notifiers: Vec<Arc<Notifier>>,
    /// The transaction with the version of what the notifiers deliver.
    pub(super) pin: Option<TransactionRef>,
    /// If the version is not known before.
    pub(super) package: Option<Package<'a>>,
}

impl NotifierPackage<'_> {
    fn package_and_wait(&mut self, target_version: u64) -> Result<(), Error> {
        if let (Some(package), false) = (self.package, self.notifiers.is_empty()) {
            self.pin = package(&mut self.notifiers, target_version)?.filter(|pin| pin.version() >= target_version);
        }
        Ok(())
    }

    pub(super) fn after_advance(&self) {
        self.notifiers.iter().for_each(|notifier| notifier.after_advance()); // Throws
    }
}

/// `TransactLogValidator`: fails if another process changed the schema in a way that is not supported.
struct Validator;

impl InstructionHandler for Validator {
    fn incompatible_schema_change(&mut self) -> Result<(), Error> {
        Err(unsupported_schema_change())
    }
}

/// Packages the notifiers before the transaction advances, when it is known to which version that is.
struct Packager<'a, 'b> {
    notifiers: &'a mut NotifierPackage<'b>,
    transaction: &'a Transaction,
}

impl InstructionHandler for Packager<'_, '_> {
    fn incompatible_schema_change(&mut self) -> Result<(), Error> {
        Err(unsupported_schema_change())
    }

    fn parse_complete(&mut self) -> Result<(), Error> {
        self.notifiers.package_and_wait(self.transaction.version_of_latest_snapshot())
        // Throws
    }
}

/// How a transaction advances.
#[derive(Clone, Copy, PartialEq)]
enum Step {
    /// To the version of the notifiers, or to the latest one.
    AdvanceRead,
    /// To the latest version, where it starts to write.
    PromoteToWrite,
}

impl Step {
    fn run(
        self,
        transaction: &Transaction,
        version: VersionId,
        handler: &mut dyn InstructionHandler,
    ) -> Result<(), Error> {
        let mut parse = |input: &mut dyn BlockStream<'_>| parse_transact_log(input, handler);
        match self {
            Step::AdvanceRead => transaction.advance_read(Some(&mut parse), version),
            Step::PromoteToWrite => transaction.promote_to_write(Some(&mut parse)),
        }
    }
}

fn advance_with_notifications(
    context: Option<Rc<BindingContext>>,
    transaction: &Transaction,
    step: Step,
    mut notifiers: NotifierPackage<'_>,
) -> Result<(), Error> {
    if notifiers.notifiers.is_empty() || notifiers.pin.is_some() {
        let version = notifiers.pin.as_ref().map_or(VersionId::LATEST, |pin| pin.version_id());
        let old_version = transaction.version();
        step.run(transaction, version, &mut Validator)?; // Throws
        if let Some(context) = context.filter(|_| old_version != transaction.version()) {
            context.did_change(Some(transaction.version())); // Throws
        }
        // The user can close the database in each callback.
        if transaction.stage() != Stage::Ready {
            notifiers.after_advance(); // Throws
        }
        return Ok(());
    }

    // Advancing to the latest version with notifiers requires that we have a point where we know what version we're going
    // to before we actually advance to that version
    {
        let _did_change = OnDrop::new(|| {
            if let Some(context) = context {
                context.did_change(Some(transaction.version()));
            }
        });
        let mut packager = Packager { notifiers: &mut notifiers, transaction };
        step.run(transaction, VersionId::LATEST, &mut packager)?; // Throws
    }
    // Without changes nothing was parsed, so the notifiers are not packaged yet.
    notifiers.package_and_wait(transaction.version())?; // Throws
    notifiers.after_advance(); // Throws
    Ok(())
}

/// `advance(transaction, context, notifiers)`: advances a read transaction, and calls the notifiers.
pub(super) fn advance(
    transaction: &Transaction,
    context: Option<Rc<BindingContext>>,
    notifiers: NotifierPackage<'_>,
) -> Result<(), Error> {
    advance_with_notifications(context, transaction, Step::AdvanceRead, notifiers)
}

/// `begin(transaction, context, notifiers)`: starts to write, and calls the notifiers.
pub(super) fn begin(
    transaction: &Transaction,
    context: Option<Rc<BindingContext>>,
    notifiers: NotifierPackage<'_>,
) -> Result<(), Error> {
    advance_with_notifications(context, transaction, Step::PromoteToWrite, notifiers)
}

/// `advance(transaction, info, version)`: advances a read transaction, and adds the changes to `info`.
pub(super) fn advance_observed(
    transaction: &Transaction,
    info: &mut TransactionChangeInfo,
    version: VersionId,
) -> Result<(), Error> {
    if info.is_empty() {
        transaction.advance_read(None, version)
    } else {
        Step::AdvanceRead.run(transaction, version, &mut TransactLogObserver::new(info))
    }
}

/// `parse(transaction, info, begin, end)`: adds the changes between two versions, which the history must have.
pub(super) fn parse(
    transaction: &Transaction,
    info: &mut TransactionChangeInfo,
    begin: u64,
    end: u64,
) -> Result<(), Error> {
    if !info.is_empty() {
        let mut observer = TransactLogObserver::new(info);
        let mut parse = |input: &mut dyn BlockStream<'_>| parse_transact_log(input, &mut observer);
        transaction.parse_history(&mut parse, begin, end)?;
    }
    Ok(())
}
