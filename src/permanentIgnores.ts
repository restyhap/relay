import type {
  IssueIgnore,
  PermanentIgnores,
  Warning,
  WarningIgnore,
} from "./types";

/** Event used to keep the shell and the diagnostics page in sync: the detail
 * carries the whole `PermanentIgnores` snapshot returned by the backend. */
export const PERMANENT_IGNORES_EVENT = "relay:permanent-ignores";

export function broadcastPermanentIgnores(next: PermanentIgnores): void {
  window.dispatchEvent(
    new CustomEvent<PermanentIgnores>(PERMANENT_IGNORES_EVENT, {
      detail: next,
    }),
  );
}

/** One config warning is identified by file + code + subject, mirroring the
 * backend store. */
export function findWarningIgnore(
  ignores: PermanentIgnores | null,
  path: string,
  warning: Warning,
): WarningIgnore | undefined {
  return ignores?.warnings.find(
    (entry) =>
      entry.path === path &&
      entry.code === warning.code &&
      (entry.subject ?? null) === (warning.subject ?? null),
  );
}

export function isWarningIgnored(
  ignores: PermanentIgnores | null,
  path: string,
  warning: Warning,
): boolean {
  return Boolean(findWarningIgnore(ignores, path, warning));
}

/** Permanent quick-fix decisions are per provider + problem kind. */
export function findIssueIgnore(
  ignores: PermanentIgnores | null,
  provider: string,
  kind: string,
): IssueIgnore | undefined {
  return ignores?.issues.find(
    (entry) => entry.provider === provider && entry.kind === kind,
  );
}

export function isIssueIgnored(
  ignores: PermanentIgnores | null,
  provider: string,
  kind: string,
): boolean {
  return Boolean(findIssueIgnore(ignores, provider, kind));
}
