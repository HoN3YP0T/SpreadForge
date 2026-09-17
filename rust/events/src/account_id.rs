/// Every account, order, fill, and risk-state record is keyed by this. A
/// plain `Uuid` alias rather than a newtype - it's already what
/// `execution::ExecutionMachine::id` uses, and account isolation is
/// enforced by keeping every account's state in its own map entry
/// (`accounts::AccountRegistry`), not by type-level ceremony here.
pub type AccountId = uuid::Uuid;
