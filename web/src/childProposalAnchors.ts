import type { ChildProposal } from "./childSessionsApi";
import type { RunStep } from "./runActivity";

type ProposalStepGroup = { id: string; role: string; steps?: RunStep[] };

/** Keep the first visible exact receipt. Missing or folded-away receipts use the pending area. */
export function indexChildProposalAnchors(groups: readonly ProposalStepGroup[], proposals: readonly ChildProposal[], sessionId: string) {
  const pending = new Map(proposals.filter((proposal) => !proposal.dismissed && proposal.params.parent_session_id === sessionId)
    .map((proposal) => [proposal.id, proposal]));
  const anchors = new Map<string, { groupId: string; stepId: string; proposal: ChildProposal }>();
  for (const group of groups) {
    if (group.role !== "activity") continue;
    for (const step of group.steps ?? []) {
      const id = step.childProposalId;
      if (!id || anchors.has(id)) continue;
      const proposal = pending.get(id);
      if (proposal) anchors.set(id, { groupId: group.id, stepId: step.id, proposal });
    }
  }
  return anchors;
}
