# Tooltip notes

A tooltip shows when the pointer rests on a control for `TOOLTIP_DELAY`. The system is `views/tooltip.rs` in the pager, and it knows nothing about models. `views/model_card.rs` builds the card of a model.

- A renderer registers its control after it draws it: `tooltip::register(buf, rect, source)`. For a control inside a longer line, `register_text(buf, row, needle, source)` finds the cells. For a list, `register_model_rows` takes each row with its model id.
- A source is a key, not a card. The card is built one time, when the tooltip shows. A registration lives for one frame.
- `TooltipSource::Model` holds a catalog id. `ModelNamed` holds an id or a display name. A name that more than one model has gets no card, because the card can then name the incorrect provider.
- A target remembers the text it covers. When something draws over it in the same frame, `Tooltip::end_frame` drops it. A popup also calls `cover(rect)`, for cells whose text it does not change.
- `AppView::tooltip` holds the pointer and the shown card. `handle_input_at_with_paste_provenance` gives it every input, so each surface gets it. `tooltip::over_frame` wraps the frame's draw function and paints the tooltip last.
- The app ticks at `TickDemand::Slow` while the pointer rests on a target that is not shown yet. A shown tooltip, and a rest beside every target, ask for no tick.
- The card leaves out a fact that nobody reported. The plain model's price never stands in for the price of a pinned endpoint.
- `models_on_screen` gives the catalogs to look in: the open subagent, the agent, the dashboard, then the app.
