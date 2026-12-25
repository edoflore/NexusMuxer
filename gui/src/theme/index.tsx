import React, { createContext, useCallback, useContext, useEffect, useMemo, useState } from "react";
import { ipcApi } from "../api/ipcClient";
import type { ThemePreference } from "../types/ipc";

export type ResolvedTheme = "dark" | "light";

const STORAGE_KEY = "nexusmuxer.theme";

function normalizeThemePreference(raw: string | null | undefined): ThemePreference {
  const clean = (raw ?? "").trim().toLowerCase();
  if (clean === "dark" || clean === "light" || clean === "system") {
    return clean;
  }
  return "system";
}

function detectSystemTheme(): ResolvedTheme {
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  }
  return "dark";
}

function applyResolvedTheme(resolved: ResolvedTheme) {
  if (typeof document !== "undefined") {
    document.documentElement.dataset.theme = resolved;
    document.documentElement.style.colorScheme = resolved;
  }
}

interface ThemeContextValue {
  preference: ThemePreference;
  resolvedTheme: ResolvedTheme;
  systemTheme: ResolvedTheme;
  setTheme: (next: ThemePreference) => Promise<void>;
}

const ThemeContext = createContext<ThemeContextValue | null>(null);

export const ThemeProvider: React.FC<{ children: React.ReactNode }> = ({ children }) => {
  const [preference, setPreference] = useState<ThemePreference>(() => {
    try {
      return normalizeThemePreference(localStorage.getItem(STORAGE_KEY));
    } catch {
      return "system";
    }
  });
  const [systemTheme, setSystemTheme] = useState<ResolvedTheme>(() => detectSystemTheme());

  const resolvedTheme: ResolvedTheme = preference === "system" ? systemTheme : preference;

  // Apply immediately when preference or OS theme changes.
  useEffect(() => {
    applyResolvedTheme(resolvedTheme);
    ipcApi.setWindowTheme(preference).catch(() => {
      // Ignore outside Tauri runtime (e.g. Vite browser preview).
    });
  }, [preference, resolvedTheme]);

  // Query the real Windows OS theme (unaffected by WebView2 per-window theme overrides)
  // and keep it updated when the OS theme changes or the window regains focus.
  useEffect(() => {
    let active = true;
    const refreshOsTheme = () => {
      ipcApi
        .getSystemTheme()
        .then((osTheme) => {
          if (!active) return;
          setSystemTheme(osTheme === "light" ? "light" : "dark");
        })
        .catch(() => {
          if (!active) return;
          setSystemTheme(detectSystemTheme());
        });
    };

    refreshOsTheme();

    const media =
      typeof window !== "undefined" && typeof window.matchMedia === "function"
        ? window.matchMedia("(prefers-color-scheme: dark)")
        : null;
    const onMediaChange = () => refreshOsTheme();
    const onFocus = () => refreshOsTheme();
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        refreshOsTheme();
      }
    };

    media?.addEventListener("change", onMediaChange);
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisibilityChange);

    return () => {
      active = false;
      media?.removeEventListener("change", onMediaChange);
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, []);

  // Reconcile persisted setting from `%AppData%\NexusMuxer\settings.json`.
  useEffect(() => {
    let active = true;
    ipcApi
      .getAppSettings()
      .then((settings) => {
        if (!active) return;
        const norm = normalizeThemePreference(settings.theme);
        setPreference(norm);
        try {
          localStorage.setItem(STORAGE_KEY, norm);
        } catch {
          // Ignore storage errors.
        }
      })
      .catch(() => {
        // Ignore outside Tauri runtime.
      });
    return () => {
      active = false;
    };
  }, []);

  const setTheme = useCallback(async (next: ThemePreference) => {
    const norm = normalizeThemePreference(next);
    setPreference(norm);
    try {
      localStorage.setItem(STORAGE_KEY, norm);
    } catch {
      // Ignore storage errors.
    }
    try {
      await ipcApi.setWindowTheme(norm);
    } catch {
      // Ignore outside Tauri runtime.
    }
    try {
      await ipcApi.saveAppSettings({ theme: norm });
    } catch {
      // Ignore outside Tauri runtime.
    }
  }, []);

  const value = useMemo<ThemeContextValue>(
    () => ({ preference, resolvedTheme, systemTheme, setTheme }),
    [preference, resolvedTheme, systemTheme, setTheme]
  );

  return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>;
};

export function useTheme(): ThemeContextValue {
  const ctx = useContext(ThemeContext);
  if (!ctx) {
    throw new Error("useTheme must be used within a ThemeProvider");
  }
  return ctx;
}
