export function shortPath(path: string): string {
  return path
    .replace(/^\/Users\/[^/]+/, "~")
    .replace(/^\/home\/[^/]+/, "~")
    .replace(/^[A-Za-z]:\\Users\\[^\\]+/, "~");
}

export function formatBytes(bytes: number): string {
  if (!bytes) return "—";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

export function formatTime(ms: number | null): string {
  if (!ms) return "—";
  const date = new Date(ms);
  const diff = Date.now() - ms;
  const minutes = Math.round(diff / 60_000);
  if (minutes < 1) return "刚刚";
  if (minutes < 60) return `${minutes} 分钟前`;
  if (minutes < 60 * 24) return `${Math.round(minutes / 60)} 小时前`;
  if (minutes < 60 * 24 * 7) return `${Math.round(minutes / 1440)} 天前`;
  return date.toLocaleDateString("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
  });
}

export function compactNumber(value: number | null | undefined): string {
  if (value == null || Number.isNaN(value)) return "—";
  if (value === 0) return "0";
  return new Intl.NumberFormat("en", {
    notation: "compact",
    maximumFractionDigits: 1,
  }).format(value);
}

export function price(value: number | null | undefined): string {
  if (value == null || Number.isNaN(value)) return "—";
  if (value === 0) return "免费";
  return `$${value.toFixed(value < 1 ? 3 : 2)}`;
}

export function scopeLabel(scope: string): string {
  return scope === "global" ? "全局" : scope === "project" ? "项目" : "环境变量";
}

/// OpenCode v2 groups the free models of its first-party `opencode` provider
/// under a "Free" label and may write "Free" back as that provider's display
/// name. Relay has always called it "OpenCode"; normalize the name so the
/// 厂商与模型 tab keeps showing "OpenCode" instead of "Free".
export function providerDisplayName(provider: {
  id: string;
  name?: string | null;
}): string | null {
  const raw = provider.name?.trim();
  if (!raw) return null;
  if (provider.id !== "opencode") return raw;
  const match = /^\s*(\d{1,3})\s*[|·.:~-]\s*(.*)$/.exec(raw);
  const base = (match ? match[2] : raw).trim();
  if (base.toLowerCase() !== "free") return raw;
  return match ? `${match[1]} | OpenCode` : "OpenCode";
}
