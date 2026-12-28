import { Button, InlineButton } from "./ui/button";
import type { Setup, SetupAction } from "../types";
import { Spinner } from "./common";

export function SetupView({
  setup,
  busy,
  onAction,
}: {
  setup: Setup;
  busy: boolean;
  onAction: (a: SetupAction) => void;
}) {
  if (setup !== "installT3") {
    return (
      <div className="view">
        <div className="view-body center">
          <p className="busy">
            <Spinner /> Checking your setup…
          </p>
        </div>
      </div>
    );
  }
  return (
    <div className="view">
      <div className="view-body setup">
        <h1 className="title">Install T3 Code</h1>
        <p className="lede">Open your remote machines and chats in the T3 Code desktop app.</p>
        <Button disabled={busy} aria-busy={busy} onClick={() => onAction("installT3")}>
          {busy ? (
            <>
              <Spinner /> Installing…
            </>
          ) : (
            "Install T3 Code"
          )}
        </Button>
        <InlineButton className="self-center" disabled={busy} onClick={() => onAction("recheck")}>
          Installed already? Check again
        </InlineButton>
      </div>
    </div>
  );
}
