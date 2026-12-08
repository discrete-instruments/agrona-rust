/// Resource managed with lifecycle timestamps and idempotent deletion.
pub trait ManagedResource {
    fn set_time_of_last_state_change(&mut self, time: i64);
    fn time_of_last_state_change(&self) -> i64;
    fn delete(&mut self);
}
