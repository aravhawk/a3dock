import { Button } from "./ui/button";
import { useState } from "react";
import { useAccountCall, errorText } from "../api";
import type { MachineView } from "../types";
import { Icon } from "./Icons";
import { Spinner } from "./common";

export function PortPreviews({ machine: m }: { machine: MachineView }) {
  const call = useAccountCall();
  const [ports, setPorts] = useState<number[] | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const awake = m.state === "idle" || m.state === "working";
  const run = async (port?: number) => {
    setBusy(true);
    setError("");
    try {
      if (port) await call("open_preview", { id: m.id, port });
      else setPorts(await call("listening_ports", { id: m.id }));
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="line is-stacked">
      <div className="summary-line">
        <span>Port previews</span>
        <Button variant="outline" size="compact" disabled={!awake || busy} onClick={() => void run()}>
          {busy && <Spinner />}{ports ? "Refresh" : "Find ports"}
        </Button>
      </div>
      {!awake ? <span className="hint">Wake this machine to find dev servers.</span> : error
        ? <p className="hint is-error" role="alert">{error}</p> : ports && !ports.length
          ? <span className="hint">No dev ports found. Start a server and refresh.</span> : ports && (
            <div className="port-list">
              {ports.map((port) => <Button variant="outline" size="compact" className="mono" key={port}
                disabled={busy} onClick={() => void run(port)}>{port}<Icon name="open" size={14} /></Button>)}
            </div>
          )}
    </div>
  );
}
