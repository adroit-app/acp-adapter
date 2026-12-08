//! Generated question forms must survive the SDK, not only JSON assertions.
use acp_adapter::acp::v1::schema::{CreateElicitationRequest, SessionId};
use acp_adapter::adapter::ChoiceQuestion;
use acp_adapter::adapter::server::choice_elicitation;

#[test]
fn a_free_text_question_is_a_valid_acp_form_in_each_protocol_version() {
    let form = choice_elicitation(
        &SessionId::new("s"),
        "q1",
        &[ChoiceQuestion {
            question: "Which folder?".into(),
            header: None,
            options: vec![],
            multiple: false,
        }],
    );
    assert_eq!(
        form["requestedSchema"]["properties"]["q0"]["type"],
        "string"
    );
    assert!(
        form["requestedSchema"]["properties"]["q0"]
            .get("oneOf")
            .is_none()
    );
    serde_json::from_value::<CreateElicitationRequest>(form.clone()).unwrap();
    #[cfg(feature = "v2")]
    serde_json::from_value::<acp_adapter::acp::v2::schema::CreateElicitationRequest>(form).unwrap();
}
