use anyhow::Result;
use serenity::all::*;

use crate::{
    framework::Data,
    utils::{collapsible, item_text, text},
};

const CUBELIFY_GIF: &[u8] = include_bytes!("../../../assets/urchin_instructions.gif");
const CUBELIFY_GIF_NAME: &str = "urchin_instructions.gif";

pub fn register() -> CreateCommand<'static> {
    CreateCommand::new("help").description("Setup guide and frequently asked questions")
}

pub async fn run(ctx: &Context, command: &CommandInteraction, data: &Data) -> Result<()> {
    let member =
        super::dashboard::ensure_member_with_key(data, command.user.id.get() as i64).await?;
    let components = build_help_view(member.api_key.as_deref().unwrap_or_default(), false);
    command
        .create_response(
            &ctx.http,
            CreateInteractionResponse::Message(
                CreateInteractionResponseMessage::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2 | MessageFlags::EPHEMERAL)
                    .add_file(CreateAttachment::bytes(CUBELIFY_GIF, CUBELIFY_GIF_NAME))
                    .components(components),
            ),
        )
        .await?;
    Ok(())
}

pub async fn handle_help_button(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let member =
        super::dashboard::ensure_member_with_key(data, component.user.id.get() as i64).await?;
    let components = build_help_view(member.api_key.as_deref().unwrap_or_default(), true);
    component
        .create_response(
            &ctx.http,
            CreateInteractionResponse::UpdateMessage(
                CreateInteractionResponseMessage::new()
                    .flags(MessageFlags::IS_COMPONENTS_V2)
                    .add_file(CreateAttachment::bytes(CUBELIFY_GIF, CUBELIFY_GIF_NAME))
                    .components(components),
            ),
        )
        .await?;
    Ok(())
}

pub async fn handle_help_back(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
) -> Result<()> {
    let discord_id = component.user.id.get() as i64;
    let repo = database::MemberRepository::new(data.db.pool());
    let Some(member) = repo.get_by_discord_id(discord_id).await? else {
        return Ok(());
    };
    let components = super::dashboard::build_dashboard_view(&member, data).await;
    crate::interact::update_message(ctx, component, components).await
}

fn build_help_view(api_key: &str, from_dashboard: bool) -> Vec<CreateComponent<'static>> {
    let setup = vec![
        item_text(
            "1. Open the **Settings** menu in Cubelify and navigate to **Integrations**\n\
             2. Under **Custom**, paste the URL below\n\
             3. Go to the **Columns** page\n\
             4. Add the **Custom Anti-Sniper Tags** column to your overlay",
        ),
        item_text(format!(
            "Your URL (click to reveal):\n||```\nhttps://api.urchin.gg/v3/cubelify?uuid={{{{id}}}}&key={api_key}\n```||"
        )),
        CreateCollapsibleItemComponent::MediaGallery(CreateMediaGallery::new(vec![
            CreateMediaGalleryItem::new(CreateUnfurledMediaItem::new(format!(
                "attachment://{CUBELIFY_GIF_NAME}"
            ))),
        ])),
    ];
    let tags = item_text(
        "<:sniper:1332971069694279690> **Sniper**\n\
         -# Used for cheating snipers. Check the tooltip date; if it's old, they may no longer be active.\n\
         <:blatantcheater:1332971082507882576> **Blatant Cheater**\n\
         -# Obvious cheats that would be impossible on a vanilla client, like scaffold, speedmine, or autoblock.\n\
         <:closetcheater:1332971236275257404> **Closet Cheater**\n\
         -# Cheats that can be more subtle, like legit scaffold, aimassist, or lagrange.\n\
         <:confirmedcheater:1332971043324821606> **Confirmed Cheater**\n\
         -# Applied to players that have been confirmed to be cheating by staff. Typically, video evidence is available for these players on request.\n\
         <:replaysneeded:1529042313773322320> **Replays Needed**\n\
         -# Used whenever staff require replays of a player for any reason. Remember to submit replays to staff, it helps us prove players legit and clear their tags.\n\
         <:caution:1332971137851850833> **Caution**\n\
         -# Special tag used for things that don't fit into any of the above categories. Only staff can apply this.",
    );

    let mut parts = vec![
        text("## Help"),
        collapsible(vec![
            CreateCollapsibleItem::new("Add Urchin to Cubelify", setup)
                .description("Set up your overlay")
                .expanded(true),
            CreateCollapsibleItem::new("What do the tags mean?", vec![tags])
                .description("The tags you'll see in your Cubelify overlay"),
            CreateCollapsibleItem::new(
                "How do I find my API key?",
                vec![item_text(
                    "It's part of your URL in the Cubelify steps above. You can also see it or regenerate it in `/dashboard`.",
                )],
            ),
            CreateCollapsibleItem::new(
                "What's a developer key?",
                vec![item_text(
                    "A separate key that can be granted access to private endpoints, for development purposes. Open a ticket in our server to request one.",
                )],
            ),
            CreateCollapsibleItem::new(
                "How do I report a cheater?",
                vec![item_text(
                    "Use the `/tag add` command with their username and the appropriate tag type. Make sure you read the rules before attempting to report or tag any account.",
                )],
            ),
        ]),
    ];
    if from_dashboard {
        parts.push(CreateContainerComponent::ActionRow(
            CreateActionRow::buttons(vec![
                CreateButton::new("help_back")
                    .label("Back")
                    .style(ButtonStyle::Secondary),
            ]),
        ));
    }
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::component_limits::assert_sendable;

    #[test]
    fn help_fits_discords_limits() {
        assert_sendable(&build_help_view("key", false));
        assert_sendable(&build_help_view("key", true));
    }
}
