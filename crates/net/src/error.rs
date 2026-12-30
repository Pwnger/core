/// The reasons are coarse on purpose: details of why cryptography failed help only an attacker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("wrong format")]
    Format,
    #[error("the check has failed")]
    Crypto,
    #[error("a repeat")]
    Replay,
    #[error("over the limit")]
    Limit,
}

pub type Result<T> = std::result::Result<T, Error>;
