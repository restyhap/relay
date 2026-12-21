import type { ReactNode } from "react";

export type Tone = "accent" | "ok" | "warn" | "danger" | "muted";

export function Badge({
  tone = "muted",
  children,
  title,
}: {
  tone?: Tone;
  children: ReactNode;
  title?: string;
}) {
  return (
    <span className={`badge badge-${tone}`} title={title}>
      {children}
    </span>
  );
}

export function Dot({ tone = "muted" }: { tone?: Tone }) {
  return <span className={`dot dot-${tone}`} aria-hidden />;
}
