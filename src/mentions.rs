//! Allow the authenticated requester to be pinged without trusting AI-supplied identities.
use poise::serenity_prelude as serenity;
use serde_json::{Value, json};

pub(crate) fn requester(user: u64) -> serenity::CreateAllowedMentions {
    serenity::CreateAllowedMentions::new()
        .users([serenity::UserId::new(user)])
        .replied_user(false)
}

/// Keep administrative messages quiet unless they actually mention their requester.
/// Other users, roles, @everyone and @here retain the message builder's deny-all policy.
pub(crate) fn allow_requester(body: &mut Value, user: u64) {
    if body["content"].as_str().is_some_and(|text| {
        text.contains(&format!("<@{user}>")) || text.contains(&format!("<@!{user}>"))
    }) {
        body["allowed_mentions"]["users"] = json!([user.to_string()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_and_slash_payloads_only_allow_the_authenticated_requester() {
        for user in crate::security::owner_ids().iter().copied().chain([2]) {
            let text = format!("<@{user}> <@123> <@&456> @everyone @here");
            let gateway = serenity::CreateMessage::new()
                .content(&text)
                .allowed_mentions(requester(user));
            let slash = poise::CreateReply::new()
                .content(&text)
                .allowed_mentions(requester(user));
            let payloads =
                [
                    serde_json::to_value(gateway).unwrap(),
                    serde_json::to_value(slash.clone().to_slash_initial_response(
                        serenity::CreateInteractionResponseMessage::new(),
                    ))
                    .unwrap(),
                    serde_json::to_value(
                        slash.clone().to_slash_initial_response_edit(
                            serenity::EditInteractionResponse::new(),
                        ),
                    )
                    .unwrap(),
                    serde_json::to_value(slash.to_slash_followup_response(
                        serenity::CreateInteractionResponseFollowup::new(),
                    ))
                    .unwrap(),
                ];
            for payload in payloads {
                assert_eq!(payload["content"], text);
                assert_eq!(
                    payload["allowed_mentions"],
                    json!({"parse":[],"users":[user.to_string()],"roles":[],"replied_user":false})
                );
            }
        }
    }
}
