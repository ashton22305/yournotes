//! The golden files are what the browser and the Python parser test against.

use yn_contracts::*;

macro_rules! golden {
    ($name:ident, $ty:ty) => {
        #[test]
        fn $name() {
            let text = include_str!(concat!(
                "../../../contracts/fixtures/",
                stringify!($name),
                ".json"
            ));
            let value: $ty = serde_json::from_str(text).unwrap();
            let expected: serde_json::Value = serde_json::from_str(text).unwrap();
            assert_eq!(serde_json::to_value(&value).unwrap(), expected);
        }
    };
}

golden!(account, model::AccountView);
golden!(notebook, model::NotebookView);
golden!(source, model::SourceView);
golden!(source_failed, model::SourceView);
golden!(conversation, model::ConversationView);
golden!(message_question, model::MessageView);
golden!(message_answer, model::MessageView);
golden!(message_not_in_material, model::MessageView);
golden!(job, model::JobView);
golden!(endpoint, model::EndpointView);
golden!(progress, model::Progress);
golden!(error, error::ErrorBody);
golden!(chat_request, wire::ChatRequest);
golden!(chat_response, wire::ChatResponse);
golden!(parsed_document, wire::ParsedDocument);
