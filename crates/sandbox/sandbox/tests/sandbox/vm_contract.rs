#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::vm;
use vm::VmWrapt;

wrapt_sandbox::provider_contract_tests!(
    VmWrapt::connect().await?,
    #[ignore = "needs the threads VM: see docs/dev-setup.md, Threads VM"]
);
