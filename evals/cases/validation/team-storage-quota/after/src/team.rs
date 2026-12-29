use crate::plan::Plan;

#[derive(Debug)]
pub struct Team {
    pub name: String,
    pub plan: Plan,
    pub used_bytes: u64,
}

impl Team {
    /// Moves the team to `plan`. Files over a smaller plan's storage are kept, but the team
    /// cannot upload more until it is under it again.
    pub fn change_plan(&mut self, plan: Plan) {
        self.plan = plan;
    }

    /// How many more bytes the team can store.
    pub fn free_bytes(&self) -> u64 {
        self.plan.storage_bytes() - self.used_bytes
    }
}
