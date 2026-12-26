import { useEffect, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import type { SizeId, UiState } from "../types";
import { cleanName, hourly, money, NAME_RE, shortDate, sizeOf, suggestName } from "../machine";
import { Icon } from "./Icons";
import { ProjectList, useLocalProjects } from "./ProjectPicker";
import { SubHeader } from "./SubHeader";

export interface NewMachineChoice {
  name: string;
  size: SizeId;
  template: boolean;
  projects: string[];
}

interface Props {
  state: UiState;
  onCreate: (choice: NewMachineChoice) => void;
  onBack: () => void;
}

export function NewMachine({ state, onCreate, onBack }: Props) {
  const taken = state.machines.map((m) => m.name);
  const [name, setName] = useState(() => suggestName(taken));
  const [size, setSize] = useState<SizeId>("small");
  const [fromTemplate, setFromTemplate] = useState(true);
  const input = useRef<HTMLInputElement>(null);
  const projects = useLocalProjects();
  const [picked, setPicked] = useState<string[]>([]);
  const toggle = (id: string) => setPicked((p) => (p.includes(id) ? p.filter((x) => x !== id) : [...p, id]));
  const rate = sizeOf(state.sizes, size)?.hourly;

  useEffect(() => {
    input.current?.select();
  }, []);

  const problem = !name
    ? "Give it a name"
    : !NAME_RE.test(name)
      ? "Start with a letter or number"
      : taken.includes(name)
        ? "You already have a machine with this name"
        : null;

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!problem) onCreate({ name, size, template: fromTemplate && !!state.template, projects: picked });
  };

  return (
    <form className="view" onSubmit={submit}>
      <SubHeader title="New machine" onBack={onBack} />
      <div className="view-body">
        <div className="field">
          <label className="section-title" htmlFor="machine-name">
            Name
          </label>
          <input
            id="machine-name"
            className="input"
            ref={input}
            aria-describedby="machine-name-hint"
            value={name}
            onChange={(e) => setName(cleanName(e.target.value))}
            spellCheck={false}
            autoComplete="off"
            aria-invalid={!!problem}
          />
          <span id="machine-name-hint" className={`hint${problem && name ? " is-error" : ""}`}>
            {problem ?? "Shows up under this name in T3 Code"}
          </span>
        </div>

        <fieldset className="field">
          <legend className="section-title">Size</legend>
          <div className="sizes" role="radiogroup">
            {state.sizes.map((s) => (
              <label key={s.id} className={`card size${size === s.id ? " is-on" : ""}`}>
                <input type="radio" name="size" value={s.id} checked={size === s.id} onChange={() => setSize(s.id)} />
                <span className="size-name capitalize">{s.id}</span>
                <span className="size-spec">{s.spec}</span>
                <span className="size-price">{hourly(s.hourly)} awake</span>
              </label>
            ))}
          </div>
        </fieldset>

        {state.template ? (
          <label className="card line is-toggle">
            <span className="line-text">
              <span className="line-title">Start from my base env</span>
              <span className="hint">
                {fromTemplate ? `Signed in as saved on ${shortDate(state.template.savedAt)}` : "A fresh machine: sign in there again"}
              </span>
            </span>
            <input
              type="checkbox"
              role="switch"
              className="switch"
              checked={fromTemplate}
              onChange={(e) => setFromTemplate(e.target.checked)}
            />
          </label>
        ) : null}

        <fieldset className="field">
          <legend className="section-title">Projects (optional)</legend>
          <div className="card pick pick-checklist" role="group" aria-label="Projects to add">
            <div className="pick-scroll">
              <ProjectList
                projects={projects}
                shown={projects.list ?? []}
                query=""
                option={(p) => {
                  const on = picked.includes(p.id);
                  // One clone per repository: another project of the same repo is already picked.
                  const sameRepo = !on && (projects.list ?? []).some((o) => o.repoKey === p.repoKey && picked.includes(o.id));
                  const flip = () => !sameRepo && toggle(p.id);
                  return {
                    role: "checkbox",
                    tabIndex: 0,
                    "aria-checked": on,
                    "aria-disabled": sameRepo,
                    className: `pick-option${on ? " is-picked" : ""}${sameRepo ? " is-done" : ""}`,
                    onClick: flip,
                    onKeyDown: (e: KeyboardEvent) => {
                      if (e.key === " " || e.key === "Enter") {
                        e.preventDefault();
                        flip();
                      }
                    },
                    badge: (
                      <span className="checkbox" aria-hidden>
                        {on ? <Icon name="check" size={11} /> : null}
                      </span>
                    ),
                  };
                }}
              />
            </div>
          </div>
          <span className="hint">Cloned from git once it's up, .env files included.</span>
        </fieldset>
      </div>
      <div className="view-foot">
        <p className="foot-note">
          {rate === undefined ? "" : `${hourly(rate)} while awake · `}disk {money(state.diskMonthlyPerGb)}/GB a month, also
          while asleep
        </p>
        <button type="submit" className="btn btn-primary btn-lg" disabled={!!problem}>
          Create machine
        </button>
      </div>
    </form>
  );
}
