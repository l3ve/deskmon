import { invoke } from "@tauri-apps/api/core";
import type { DocumentCitation } from "../documentCollectionClient";
import type { Attachment, AttachmentConflict } from "./attachments";
import type { ArchiveReference } from "./archives";
import type { DraftComposer } from "./composer";
import { sameDraft, type DraftPart, type DraftSelection } from "./draft";
import type { MemoryFeedback } from "./memory-state";
import type { PermissionLevel, SessionPermissionGrant } from "./permissions";
import type { WebSearch } from "./web-search";

export const CONVERSATION_STATE_EVENT = "deskmon-assistant-state";
export const PRESENTATION_HANDOFF_EVENT = "deskmon-assistant-presentation-request";
export const PRESENTATION_RESUME_EVENT = "deskmon-assistant-presentation-resume";

export type ConversationPresentation = "closed" | "pet" | "full";
export interface ConversationTarget {
  kind: "reply" | "citations" | "approval" | "conflict" | "editor" | "expiredRequest" | "modelService";
  id?: number | null;
}

export interface PresentationHandoff {
  id: number;
  presentation: ConversationPresentation;
  presentationRevision: number;
}

export interface SharedDraft {
  parts: DraftPart[];
  selection: DraftSelection;
  revision: number;
}

export interface Message {
  role: "user" | "assistant";
  text: string;
  replyId?: number;
  totalTokens?: number | null;
  usedSkills?: string[];
  webSearches?: WebSearch[];
  documentCitations?: DocumentCitation[];
  completed?: boolean;
  memoryFeedback?: MemoryFeedback | null;
}

export interface ConversationSnapshot {
  revision: number;
  scopeId: number;
  presentation: ConversationPresentation;
  presentationRevision: number;
  target: ConversationTarget | null;
  targetRevision: number;
  draft: SharedDraft;
  submitting: boolean;
  keyConfigured: boolean;
  providerName: string | null;
  messages: Message[];
  replyRunning: boolean;
  error: string | null;
  approval?: ApprovalCard | null;
  sessionGrants?: SessionPermissionGrant[];
  attachments: Attachment[];
  archiveReferences?: ArchiveReference[];
  documentCollectionEnabled: boolean;
  attachmentConflict: AttachmentConflict | null;
  contextRevision: number;
  canCompact: boolean;
  compacting: boolean;
  compactionResultId?: number | null;
  contextLimit: "estimated" | "model" | "followUp" | null;
  rejectedDraft: { id: number; parts: DraftPart[] } | null;
}

export interface ContextUsage {
  limit: number | null;
  estimatedTokens: number;
  blocked: boolean;
  draftTooLarge: boolean;
}

export interface DraftCheck {
  context: ContextUsage;
  error: string | null;
}

export interface ApprovalCard {
  id: number;
  toolName: string;
  kind: "fileRead" | "fileEdit" | "directoryRead" | "bash" | "webSearch" | "conversationArchive";
  path: string;
  oldText: string | null;
  newText: string | null;
  requiredLevel: PermissionLevel | null;
  directories: string[];
  bash?: BashApproval;
  webSearch?: { query: string; provider: string };
  archive?: { startedAt: number | null; sourceTitle?: string; description: string };
}

export interface BashApproval {
  command: string;
  cwd: string;
  directories: { path: string; access: 1 | 2 }[];
  network: boolean;
}

type DraftContents = Omit<SharedDraft, "revision">;
type PendingDraft = DraftContents & { edited: boolean };

interface EditSession {
  scopeId: number;
  presentationRevision: number;
  shared: SharedDraft;
  pending: PendingDraft | null;
  saving: Promise<void> | null;
  released: boolean;
}

export async function completePresentationHandoff(request: PresentationHandoff, ready: boolean): Promise<void> {
  const { id, presentationRevision } = request;
  await invoke("assistant_complete_presentation_handoff", { id, presentationRevision, ready });
}

export class ConversationDraft {
  private session: EditSession | null = null;
  private projecting = false;
  private handoff = 0;

  constructor(
    private readonly presentation: Exclude<ConversationPresentation, "closed">,
    private readonly editor: DraftComposer,
    private readonly onError: (message: string) => void,
  ) {
    editor.setEditable(false);
    editor.root.addEventListener("compositionend", () => {
      window.setTimeout(() => { if (this.session) this.project(this.session); }, 0);
    });
  }

  accept(snapshot: ConversationSnapshot): void {
    if (snapshot.presentation !== this.presentation) {
      this.session = null;
      this.editor.setEditable(false);
      return;
    }
    const { scopeId, presentationRevision, draft } = snapshot;
    if (this.session?.scopeId !== scopeId || this.session.presentationRevision !== presentationRevision) {
      this.session = { scopeId, presentationRevision, shared: draft, pending: null, saving: null, released: false };
      this.editor.setEditable(true);
    } else if (draft.revision >= this.session.shared.revision) {
      this.session.shared = draft;
    }
    this.project(this.session);
  }

  changed(): void { this.recordChange(true); }

  selectionChanged(): void { this.recordChange(false); }

  private recordChange(edited: boolean): void {
    const session = this.session;
    if (!session || session.released || this.projecting || this.editor.isComposing) return;
    session.pending = {
      parts: [...this.editor.draft], selection: this.editor.currentSelection,
      edited: edited || Boolean(session.pending?.edited),
    };
    queueMicrotask(() => {
      if (this.session === session && session.pending) {
        void this.persist(session).catch(error => {
          if (this.session === session) this.onError(String(error));
        });
      }
    });
  }

  async flush(): Promise<{ scopeId: number; presentationRevision: number; revision: number }> {
    const session = this.session;
    if (!session) throw new Error("对话已切换到另一界面");
    while (session.pending || session.saving) await this.persist(session);
    if (this.session !== session) throw new Error("对话已切换到另一界面");
    return { scopeId: session.scopeId, presentationRevision: session.presentationRevision, revision: session.shared.revision };
  }

  async release(epoch: number): Promise<void> {
    const session = this.session;
    if (!session || session.presentationRevision !== epoch) throw new Error("对话已切换到另一界面");
    const handoff = ++this.handoff;
    await this.editor.finishComposition();
    if (this.session !== session || this.handoff !== handoff) throw new Error("对话已切换到另一界面");
    session.released = true;
    this.editor.setEditable(false);
    await this.flush();
  }

  resume(epoch: number): void {
    const session = this.session;
    if (!session || session.presentationRevision !== epoch) return;
    this.handoff += 1;
    session.released = false;
    this.editor.setEditable(true);
  }

  private persist(session: EditSession): Promise<void> {
    if (session.saving) return session.saving;
    session.saving = this.savePending(session).finally(() => {
      session.saving = null;
      this.project(session);
    });
    return session.saving;
  }

  private async savePending(session: EditSession): Promise<void> {
    while (this.session === session && session.pending) {
      const desired = session.pending;
      session.pending = null;
      const { scopeId, presentationRevision, shared } = session;
      const { edited, ...contents } = desired;
      if (sameContents(contents, shared) || (!edited && !sameDraft(contents.parts, shared.parts))) continue;
      try {
        const saved = await invoke<SharedDraft>("assistant_save_draft", {
          scopeId, presentationRevision, revision: shared.revision, ...contents,
        });
        if (saved.revision >= session.shared.revision) session.shared = saved;
      } catch (reason) {
        // A send may clear the submitted version while this editor is writing its next draft.
        const snapshot = await invoke<ConversationSnapshot>("assistant_snapshot").catch(() => null);
        if (snapshot && (snapshot.scopeId !== scopeId || snapshot.presentationRevision !== presentationRevision)) {
          throw reason;
        }
        const latest = snapshot?.draft;
        if (latest && latest.revision > session.shared.revision) session.shared = latest;
        if (session.shared.revision <= shared.revision) {
          session.pending ??= desired;
          throw reason;
        }
        if (edited || sameDraft(contents.parts, session.shared.parts)) session.pending ??= desired;
      }
    }
  }

  private project(session: EditSession): void {
    if (session !== this.session || session.pending || session.saving || this.editor.isComposing) return;
    const rendered = { parts: this.editor.draft, selection: this.editor.currentSelection };
    if (sameContents(rendered, session.shared)) return;
    this.projecting = true;
    try {
      this.editor.restoreDraft(session.shared.parts, session.shared.selection);
    } finally {
      this.projecting = false;
    }
  }
}

function sameContents(
  left: { parts: readonly DraftPart[]; selection: DraftSelection },
  right: DraftContents,
): boolean {
  return sameDraft(left.parts, right.parts) && left.selection.start === right.selection.start
    && left.selection.end === right.selection.end;
}
