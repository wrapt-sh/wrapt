#[test]
fn service_contracts_are_dyn_safe() {
    let _: Option<&dyn crate::AiService> = None;
    let _: Option<&dyn crate::WebSearch> = None;
    let _: Option<&dyn crate::Toolbelt> = None;
    let _: Option<&dyn crate::BatchOriginals> = None;
}
