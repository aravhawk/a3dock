import { APP_NAME } from "../cloud";
import { useEffect, type ReactNode } from "react";
import { Icon, Mark } from "./Icons";

/** The list's and setup's header: the brand, and what's passed as `children` on the right. */
export function Header({ children }: { children?: ReactNode }) {
  return (
    <header className="topbar">
      <div className="brand">
        <Mark />
        <span>{APP_NAME}</span>
      </div>
      {children}
    </header>
  );
}

/** Back button + title for sub-views. Escape also goes back. */
export function SubHeader({ title, onBack, children }: { title: string; onBack: () => void; children?: ReactNode }) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && !e.defaultPrevented && onBack();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onBack]);

  return (
    <header className="topbar is-sub">
      <button type="button" className="btn btn-icon btn-ghost" onClick={onBack} aria-label="Back">
        <Icon name="back" />
      </button>
      <h1>{title}</h1>
      {children}
    </header>
  );
}
