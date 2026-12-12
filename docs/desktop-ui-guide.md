# AssetCraft Desktop UI Guide

Use this guide when changing an AssetCraft window, dialog, control, or viewer. Reuse Craft components and theme tokens so the same interaction looks and behaves consistently across workspaces, themes, and platforms.

## Layout and controls

- Keep toolbar and status-bar controls completely inside their allotted strip. Vertically center the row against the full strip height, then select control sizes that fit. Check the control bounds and visible padding at compact window sizes.
- Use toggle controls for persistent on/off states such as Navigation and the Inspector. Keep the control name and ID stable, show the current state visually, and expose that state to assistive technology. Preserve focus when the layout changes.
- Reuse the complete player panel for moving media. Video, animated GIF, and animated WebP place the preview, timeline, and controls inside one bordered panel. Keep image zoom and pan available for animated images.
- In the 3D viewer, fit the render to the available rectangular viewport with consistent model proportions. Keep the orientation axes and the compact navigation controls together at the right edge.
- Give selectable diagnostics a standard keyboard copy path. When users need the full report, provide an explicit copy action that includes its title, status, and details. Verify clipboard fixes by pasting into a separate process on a supported desktop. A generated egui output command verifies the widget interaction alone.

## Operation results

Show completion, failure, and cancellation messages in the window’s notification layer, outside the content flow of workspaces and dialogs. Use the Craft shell’s toast presentation so a model installation or other result leaves controls in place. Keep current state and progress in the relevant panel, and keep job reports retrievable from **Jobs**. Announce results through the shell’s accessibility mechanism.

## Widget identity and regression checks

- Scope dialogs and custom interactive regions by purpose. Give each repeated card, row, and control an ID derived from its stable model or item key. Keep IDs stable when labels, selection, ordering, or layout change.
- When combining catalog and preview properties, merge equivalent fields before building the table. Give each table its own scope and supply one unique key per row.
- Give custom clickable surfaces their own scoped interaction ID. Register raw egui interactions only during the interactive pass. During a Craft measurement or egui sizing pass, lay out the contents without registering the same hit target at provisional bounds.
- Treat egui’s **First use**, **Second use**, and **Double use** widget ID diagnostics as regressions. Reproduce the affected screen with the underlying workspace mounted, then verify the affected views after opening, resizing, changing selection, and reopening where applicable.
- For layout and focus regressions, assert the relationship that matters, such as a button centered within the status bar or playback controls inside the same border as the preview. Exercise the normal app rendering path and inspect both the visible output and the accessibility tree when reviewing a screenshot.

See the [AI development guide](ai-development-guide.md) for workspace checks and the [Craft accessibility standard](https://github.com/storytold/craft-contrib/blob/e0bf5c9a60fc25b61fd7c1f4f4efb8cea33b3c8b/standards/accessibility.md) for keyboard and assistive-technology requirements.
