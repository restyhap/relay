import { createContext, useCallback, useContext, type ReactNode } from "react";
import { Toaster, toast as sonner } from "sonner";

export type ToastTone = "ok" | "danger" | "info";

/** Default visible time of one toast (ms). Overridable per call or per app. */
export const TOAST_DEFAULT_MS = 2000;

const MIN_MS = 800;
const MAX_MS = 15000;

/** `durationMs` is optional: callers that don't care use the app setting. */
type PushToast = (tone: ToastTone, text: string, durationMs?: number) => void;

const ToastContext = createContext<PushToast>(() => undefined);

function clampDuration(ms: number): number {
  if (!Number.isFinite(ms)) return TOAST_DEFAULT_MS;
  return Math.min(MAX_MS, Math.max(MIN_MS, Math.round(ms)));
}

/**
 * App-wide toast host. The rendering, stacking and exit animation come from
 * `sonner`; this wrapper only maps the app's three tones and the user's
 * configured duration onto it, so every page shares one message mechanism.
 */
export function ToastProvider({
  children,
  durationMs = TOAST_DEFAULT_MS,
}: {
  children: ReactNode;
  durationMs?: number;
}) {
  const push = useCallback<PushToast>(
    (tone, text, overrideMs) => {
      if (!text.trim()) return;
      // Errors get a longer floor so they can actually be read.
      const fallback = tone === "danger" ? Math.max(durationMs, 5000) : durationMs;
      const duration = clampDuration(overrideMs ?? fallback);
      if (tone === "ok") sonner.success(text, { duration });
      else if (tone === "danger") sonner.error(text, { duration });
      else sonner.info(text, { duration });
    },
    [durationMs],
  );

  return (
    <ToastContext.Provider value={push}>
      {children}
      <Toaster
        position="top-center"
        // 不受 OS 偏好影响：让 sonner 跟随应用的 --panel/--ink 变量，而不是自带黑白色板
        theme="light"
        duration={durationMs}
        visibleToasts={4}
        offset={16}
        richColors
        toastOptions={{ className: "relay-toast" }}
      />
    </ToastContext.Provider>
  );
}

export function useToast(): PushToast {
  return useContext(ToastContext);
}

/** Adapter for existing `setNote` / `setError` state setters: a non-empty
 * value becomes a toast, `null` clears nothing (the toast times out). */
export function useToastMessage(tone: ToastTone): (text: string | null | undefined) => void {
  const toast = useToast();
  return useCallback(
    (text) => {
      if (text) toast(tone, text);
    },
    [toast, tone],
  );
}
