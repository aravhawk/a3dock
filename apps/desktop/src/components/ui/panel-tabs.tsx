// Geometry and active states from T3 Code's RightPanelTabs at a04b1b19.
// Base UI handles keyboard navigation and the tab/panel relationships.
import { Tabs } from "@base-ui/react/tabs";
import { cn } from "./utils";

export function PanelTab({ children, value }: { children: React.ReactNode; value: string }) {
  return (
    <Tabs.Tab
      value={value}
      className={cn(
        "cursor-pointer group/tab relative isolate flex h-6 max-w-36 shrink-0 items-center gap-0.5 rounded-md pr-2 pl-1.5 text-xs",
        "data-active:bg-accent data-active:text-foreground",
        "not-data-active:text-muted-foreground not-data-active:hover:bg-accent/60 not-data-active:hover:text-foreground",
        "focus-visible:ring-ring focus-visible:ring-2 focus-visible:outline-none",
      )}
    >
      {children}
    </Tabs.Tab>
  );
}

export { Tabs };
