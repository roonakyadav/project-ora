import { useEffect, useState } from "react";

export type ThemePreference = "system" | "light" | "dark";

const STORAGE_KEY = "ora-color-scheme";

export function getStoredThemePreference(): ThemePreference {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (raw === "light" || raw === "dark") {
      return raw;
    }
  } catch {
    /* Ignore storage access errors in restricted runtimes */
  }
  return "system";
}

export function getSystemColorScheme(): "light" | "dark" {
  if (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-color-scheme: dark)").matches
  ) {
    return "dark";
  }
  return "light";
}

export function applyThemePreference(pref: ThemePreference): void {
  const metaContent = pref === "system" ? "light dark" : pref;
  const meta = document.querySelector<HTMLMetaElement>(
    'meta[name="color-scheme"]'
  );
  if (meta) {
    meta.content = metaContent;
  }

  const root = document.documentElement;
  root.style.colorScheme = metaContent;
  if (pref === "system") {
    root.removeAttribute("data-theme");
  } else {
    root.setAttribute("data-theme", pref);
  }
}

export function setThemePreference(pref: ThemePreference): void {
  try {
    if (pref === "system") {
      window.localStorage.removeItem(STORAGE_KEY);
    } else {
      window.localStorage.setItem(STORAGE_KEY, pref);
    }
  } catch {
    /* Ignore storage access errors cleanly */
  }
  applyThemePreference(pref);
}

export function initTheme(): ThemePreference {
  const pref = getStoredThemePreference();
  applyThemePreference(pref);
  return pref;
}

export function useThemePreference(): {
  preference: ThemePreference;
  systemScheme: "light" | "dark";
  resolvedScheme: "light" | "dark";
  setPreference: (next: ThemePreference) => void;
} {
  const [preference, setPrefState] = useState<ThemePreference>(
    getStoredThemePreference
  );
  const [systemScheme, setSystemScheme] = useState<"light" | "dark">(
    getSystemColorScheme
  );

  useEffect(() => {
    applyThemePreference(preference);
  }, [preference]);

  useEffect(() => {
    if (typeof window.matchMedia !== "function") return;
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const onSystemChange = (event: MediaQueryListEvent) => {
      setSystemScheme(event.matches ? "dark" : "light");
    };
    mq.addEventListener("change", onSystemChange);

    const onStorage = (event: StorageEvent) => {
      if (event.key === STORAGE_KEY) {
        const next = getStoredThemePreference();
        setPrefState(next);
        applyThemePreference(next);
      }
    };
    window.addEventListener("storage", onStorage);

    return () => {
      mq.removeEventListener("change", onSystemChange);
      window.removeEventListener("storage", onStorage);
    };
  }, []);

  const setPreference = (next: ThemePreference) => {
    setThemePreference(next);
    setPrefState(next);
  };

  return {
    preference,
    systemScheme,
    resolvedScheme: preference === "system" ? systemScheme : preference,
    setPreference,
  };
}
