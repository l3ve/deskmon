export type PermissionLevel = 0 | 1 | 2;
export type GlobalPermissionLevel = PermissionLevel | 3;
export interface DirectoryPermissionRule {
  path: string;
  level: PermissionLevel;
}
export interface ToolPermissions {
  defaultLevel: GlobalPermissionLevel;
  directories: DirectoryPermissionRule[];
}
export interface SessionPermissionGrant {
  id: number;
  path: string;
  kind: "file" | "directory" | "bashDirectory";
  level: PermissionLevel;
}
export interface PermissionSnapshot {
  revision: number;
  grants: SessionPermissionGrant[];
}

export function sessionPermissionDescription(grant: SessionPermissionGrant): string {
  if (grant.kind === "bashDirectory") {
    return `Bash 目录及子目录 · ${grant.level === 2 ? "读写" : "只读"}`;
  }
  return `${grant.kind === "file" ? "文件" : "目录及子目录"} · ${grant.level} 级 · 0–2 级下覆盖持久设置`;
}
