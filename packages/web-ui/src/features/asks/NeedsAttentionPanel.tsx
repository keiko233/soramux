/**
 * Ask/approval inbox placeholder.
 *
 * ACP permission requests arrive on the event stream as `AskRequest` with
 * `kind = AskKind.PERMISSION`; the interactive resolution UI is wired in a later
 * phase. This panel only reserves the layout slot for the minimalist workspace.
 */
export function NeedsAttentionPanel() {
  return (
    <section className="rounded-lg border border-border bg-surface-raised p-4">
      <h2 className="mb-2 text-sm font-semibold text-text-primary">Needs Attention</h2>
      <p className="text-xs text-text-muted">No pending approvals or questions.</p>
    </section>
  );
}
