import { NativeSelect } from "./ui/native-select";
import { useState } from "react";
import { useAccountCall, errorText } from "../api";
import type { TerminalRequest } from "../cloud";
import { Icon } from "./Icons";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { PanelTab, Tabs } from "./ui/panel-tabs";

const logs = { t3: "T3 Code", watchdog: "Watchdog", gateway: "Gateway", boot: "Supervisor" };

/** The footer's Open terminal is always a clean login shell. These options are
 * per machine, in memory only. Never persist or log a user's command. */
export function TerminalPanel({ id, disabled }: { id: string; disabled: boolean }) {
  const call = useAccountCall();
  const [session, setSession] = useState("main");
  const [command, setCommand] = useState("");
  const [service, setService] = useState<keyof typeof logs>("t3");
  const [opening, setOpening] = useState(false);
  const [error, setError] = useState("");

  const open = async (request: TerminalRequest) => {
    if (opening || disabled) return;
    setError("");
    setOpening(true);
    try {
      await call("open_terminal", { id, request });
      if (request.kind === "command") setCommand("");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setOpening(false);
    }
  };
  const submit = (request: TerminalRequest, label: string, valid = true) => (
    <Button variant="outline" size="compact" disabled={disabled || opening || !valid} onClick={() => void open(request)}>
      {opening ? "Opening…" : label}
    </Button>
  );
  return (
    <details className="card more terminal" onToggle={(e) => {
      if (e.currentTarget.open) e.currentTarget.scrollIntoView({ block: "nearest" });
    }}>
      <summary className="line">
        <Icon name="terminal" size={15} />
        <span className="line-main line-title">Terminal options</span>
        <Icon name="chevron" size={14} />
      </summary>
      <Tabs.Root defaultValue="attach" className="terminal-tabs" onValueChange={() => setError("")}>
        <Tabs.List aria-label="Terminal mode">
          <PanelTab value="attach">Attach</PanelTab>
          <PanelTab value="command">Command</PanelTab>
          <PanelTab value="logs">Logs</PanelTab>
          <PanelTab value="diagnostics">Diagnostics</PanelTab>
        </Tabs.List>
        <Tabs.Panel value="attach">
          <label className="field"><span className="hint">Create or rejoin a named tmux session</span>
            <Input nativeInput size="compact" font="mono" value={session} maxLength={48} autoComplete="off"
              onChange={(e) => setSession(e.target.value)} />
          </label>
          {submit({ kind: "attach", session }, "Attach", /^[a-z0-9][a-z0-9_-]{0,47}$/i.test(session))}
        </Tabs.Panel>
        <Tabs.Panel value="command">
          <label className="field"><span className="hint">Run in a new shell on this machine</span>
            <Input nativeInput size="compact" font="mono" value={command} placeholder="git status" autoComplete="off"
              spellCheck={false} onChange={(e) => setCommand(e.target.value)} />
          </label>
          {submit({ kind: "command", command }, "Run", !!command.trim() && new TextEncoder().encode(command).length <= 4096)}
        </Tabs.Panel>
        <Tabs.Panel value="logs">
          <label className="field"><span className="hint">Follow service output</span>
            <NativeSelect value={service} onChange={(e) => setService(e.target.value as keyof typeof logs)}>
              {Object.entries(logs).map(([id, name]) => <option key={id} value={id}>{name}</option>)}
            </NativeSelect>
          </label>
          {submit({ kind: "logs", service }, "View logs")}
        </Tabs.Panel>
        <Tabs.Panel value="diagnostics">
          <span className="hint">Check T3, the supervisor, disk and memory.</span>
          {submit({ kind: "diagnostics" }, "Check")}
        </Tabs.Panel>
        {error && <p role="alert" className="hint is-error">{error}</p>}
      </Tabs.Root>
    </details>
  );
}
