use anyhow::Result;
use serenity::all::*;

use crate::commands::blacklist::appeal::TICKET_URL;
use crate::interact::section_text;
use crate::utils::{separator, text};

const NEW_ISSUE_URL: &str = "https://github.com/UrchinGG/coral/issues/new/choose";

pub fn register() -> CreateCommand<'static> {
    CreateCommand::new("bug").description("Report a bug")
}

pub async fn run(ctx: &Context, command: &CommandInteraction) -> Result<()> {
    command
        .create_response(
            &ctx.http,
            CreateInteractionResponse::Message(
                CreateInteractionResponseMessage::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2 | MessageFlags::EPHEMERAL)
                    .components(build_bug_view()),
            ),
        )
        .await?;
    Ok(())
}

fn build_bug_view() -> Vec<CreateComponent<'static>> {
    vec![CreateComponent::Container(CreateContainer::new(vec![
        text("## Report a bug"),
        separator(),
        link_row(
            "**GitHub** (preferred)\n-# Open an issue so we can track the fix",
            "Open an issue",
            NEW_ISSUE_URL,
        ),
        separator(),
        link_row(
            "**Support ticket**\n-# Talk to staff in the [Urchin Discord](https://discord.gg/urchin)",
            "Open a ticket",
            TICKET_URL,
        ),
    ]))]
}

fn link_row(
    body: &'static str,
    label: &'static str,
    url: &'static str,
) -> CreateContainerComponent<'static> {
    CreateContainerComponent::Section(CreateSection::new(
        vec![section_text(body)],
        CreateSectionAccessory::Button(CreateButton::new_link(url).label(label)),
    ))
}
