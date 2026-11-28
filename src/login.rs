/// Placeholder; the real provider arrives with the login task.
pub trait LoginProvider: Send + Sync {}

/// Trivial implementation used until a real provider exists.
pub struct NoLogin;

impl LoginProvider for NoLogin {}
