import { useQuery } from "@tanstack/react-query";
import { listChildProposals } from "./childSessionsApi";

export const childProposalsKey = (parent: string) => ["child-session-proposals", parent];

export function useChildProposals(parent: string, enabled = true) {
  return useQuery({
    queryKey: childProposalsKey(parent),
    queryFn: ({ signal }) => listChildProposals(parent, signal),
    enabled,
    refetchInterval: 4000,
    retry: false,
  });
}
