import { invoke } from "@tauri-apps/api/core";

export const DOCUMENT_COLLECTION_CHANGED = "deskmon-document-collection-state";

export interface DocumentCollectionChatState {
  revision: number;
  configured: boolean;
  availability: "idle" | "updating" | "unavailable";
}

export interface DocumentCollectionStatus {
  revision: number;
  directory: string | null;
  enabledByDefault: boolean;
  updating: boolean;
  usable: boolean;
  error: string | null;
  semanticModel: DocumentCollectionSemanticModel;
  retrievalMode: DocumentCollectionRetrievalMode;
  semanticIndex: DocumentCollectionSemanticIndex;
  files: {
    readableCount: number;
    issues: { relativePath: string; kind: "partial" | "failed"; reason: string }[];
    unreadableDirectories: { relativePath: string; reason: string }[];
  };
}

export type DocumentCollectionRetrievalMode = "bm25" | "vector" | "hybrid";

export type DocumentCollectionSemanticModel =
  | { kind: "checking" }
  | { kind: "missing"; totalBytes: number }
  | { kind: "downloading"; downloadedBytes: number; totalBytes: number }
  | { kind: "ready"; version: string; label: string; update: DocumentCollectionModelUpdate | null }
  | { kind: "incompatible" | "failed"; error: string };

type DocumentCollectionModelUpdate = { version: string; label: string } & (
  | { kind: "available" | "waiting" }
  | { kind: "downloading"; downloadedBytes: number; totalBytes: number }
  | { kind: "building"; completed: number; total: number }
  | { kind: "failed"; error: string }
);

type DocumentCollectionSemanticIndex =
  | { kind: "waiting" | "ready" }
  | { kind: "building"; completed: number; total: number }
  | { kind: "failed"; error: string };

interface TableCell {
  table: number;
  row: number;
  cell: number;
}

export type DocumentLocation =
  | { kind: "lines"; heading: string | null; startLine: number; endLine: number }
  | { kind: "pdfPage"; page: number }
  | { kind: "wordParagraph"; heading: string | null; paragraph: number }
  | {
    kind: "wordTableRow";
    heading: string | null;
    parentCells: TableCell[];
    table: number;
    row: number;
    startCell: number;
    endCell: number;
  };

export interface DocumentCitation {
  id: number;
  marker: string;
  relativePath: string;
  location: DocumentLocation;
  excerpt: string;
}

export function getDocumentCollectionChatState(): Promise<DocumentCollectionChatState> {
  return invoke("document_collection_chat_state");
}

export function getDocumentCollectionStatus(): Promise<DocumentCollectionStatus> {
  return invoke("document_collection_status");
}

export function chooseDocumentCollectionDirectory(): Promise<void> {
  return invoke("document_collection_choose_directory");
}

export function removeDocumentCollectionDirectory(): Promise<void> {
  return invoke("document_collection_remove_directory");
}

export function downloadDocumentCollectionModel(): Promise<void> {
  return invoke("document_collection_download_model");
}

export function updateDocumentCollectionModel(): Promise<void> {
  return invoke("document_collection_update_model");
}

export function retryDocumentCollectionSemanticIndex(): Promise<void> {
  return invoke("document_collection_retry_semantic_index");
}

export function setDocumentCollectionRetrievalMode(mode: DocumentCollectionRetrievalMode): Promise<void> {
  return invoke("document_collection_set_retrieval_mode", { mode });
}

export function setDocumentCollectionDefault(enabled: boolean): Promise<void> {
  return invoke("document_collection_set_default", { enabled });
}

export function openDocumentCitation(replyId: number, citationId: number): Promise<void> {
  return invoke("document_collection_open_citation", { replyId, citationId });
}
