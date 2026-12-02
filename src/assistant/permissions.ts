export type PermissionLevel = 0 | 1 | 2;
export interface DirectoryPermissionRule {
  path: string;
  level: PermissionLevel;
}
export interface ToolPermissions {
  defaultLevel: PermissionLevel;
  directories: DirectoryPermissionRule[];
}
export interface SessionPermissionGrant {
  id: number;
  path: string;
  kind: "file" | "directory";
  level: PermissionLevel;
}
export interface PermissionSnapshot {
  revision: number;
  grants: SessionPermissionGrant[];
}
