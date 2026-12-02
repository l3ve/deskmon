export interface RememberItem {
  id: string;
  text: string;
  preview: string;
  truncated: boolean;
}

export interface MemoryChainSummary {
  id: string;
  name: string;
  note: string | null;
  valueCount: number;
  pinned: boolean;
}

export interface RememberSnapshot {
  recent: RememberItem[];
  chains: MemoryChainSummary[];
  error: string | null;
  recentLimit: number;
  chainLimit: number;
}
