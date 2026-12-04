use spark_common::events::{
    TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind, TurnStreamSource,
};

/// The latest visible assistant text in `events` and its block's source,
/// including a block cut off mid-delta; reasoning and subagents' text never
/// count. A turn the user stopped settles with it.
pub fn latest_assistant_text(events: &[TurnStreamEvent]) -> Option<(TurnStreamSource, String)> {
    let latest = events.iter().rev().find(|event| {
        event.channel == Some(TurnStreamChannel::Assistant)
            && event.source.parent_call_id.is_none()
            && matches!(
                event.kind,
                TurnStreamEventKind::ContentDelta | TurnStreamEventKind::ContentCompleted
            )
    })?;
    let text = if latest.kind == TurnStreamEventKind::ContentCompleted {
        latest.content_delta.clone().unwrap_or_default()
    } else {
        // Without item ids, the block starts after the previous completed reply.
        let mut deltas = events
            .iter()
            .rev()
            .filter(|event| {
                event.channel == Some(TurnStreamChannel::Assistant)
                    && event.source.parent_call_id.is_none()
                    && event.source.item_id == latest.source.item_id
            })
            .take_while(|event| event.kind != TurnStreamEventKind::ContentCompleted)
            .filter(|event| event.kind == TurnStreamEventKind::ContentDelta)
            .filter_map(|event| event.content_delta.as_deref())
            .collect::<Vec<_>>();
        deltas.reverse();
        deltas.concat()
    };
    Some((latest.source.clone(), text))
}
