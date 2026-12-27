import { currentProvider, sizeSpecs, type LaunchOptions } from "../cloud";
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
  options: LaunchOptions;
}

interface Props {
  state: UiState;
  onCreate: (choice: NewMachineChoice) => void;
  onBack: () => void;
}

export function NewMachine({ state, onCreate, onBack }: Props) {
  const provider = currentProvider(state);
  const caps = provider.capabilities;
  const [source, setSource] = useState(state.catalog.active);
  const [custom, setCustom] = useState("");
  const [secrets, setSecrets] = useState("");
  const [gpu, setGpu] = useState("");
  const image = source === "@custom" ? custom.trim() : source;
  const specs = sizeSpecs[provider.id];
  const showSize = caps.resize || (specs && !(image && ["daytona", "blaxel"].includes(provider.id)));
  const taken = state.machines.map((m) => m.name);
  const [name, setName] = useState(() => suggestName(taken));
  const [size, setSize] = useState<SizeId>("small");
  const [fromTemplate, setFromTemplate] = useState(true);
  const input = useRef<HTMLInputElement>(null);
  const projects = useLocalProjects();
  const [picked, setPicked] = useState<string[]>([]);
  const toggle = (id: string) => setPicked((p) => (p.includes(id) ? p.filter((x) => x !== id) : [...p, id]));
  const rate = caps.resize ? sizeOf(state.sizes, size)?.hourly : undefined;

  useEffect(() => {
    input.current?.select();
  }, []);

  const problem = !name
    ? "Give it a name"
    : !NAME_RE.test(name)
      ? "Start with a letter or number"
      : taken.includes(name)
        ? "You already have a machine with this name"
        : source === "@custom" && !image ? "Enter a template reference"
        : null;

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!problem) onCreate({
      name, size: showSize ? size : "small", template: fromTemplate && !!state.template, projects: picked,
      options: { template: image, secrets: secrets.trim().split(/[\s,]+/).filter(Boolean), gpu },
    });
  };

  return (
    <form className="view" onSubmit={submit}>
      <SubHeader title={provider.id === "ssh" ? "Attach host" : "New machine"} onBack={onBack}>
        <span className="badge provider-badge">{provider.name}</span>
      </SubHeader>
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

        {provider.template && <label className="field">
          <span className="section-title">Template</span>
          <select className="input" value={source} onChange={(e) => setSource(e.target.value)}>
            <option value="">Provider default</option>
            {state.catalog.images.map((i) => <option key={i.reference} value={i.reference}>{i.name}</option>)}
            <option value="@custom">Use another image…</option>
          </select>
        </label>}
        {source === "@custom" && <label className="field">
          <span className="section-title">{provider.template}</span>
          <input className="input mono" value={custom} autoComplete="off" onChange={(e) => setCustom(e.target.value)} />
          {provider.id === "instabox" && <span className="hint">Prefix a snapshot ID with “snapshot:”.</span>}
        </label>}
        {caps.secretProxy && <label className="field">
          <span className="section-title">Org Secrets (optional)</span>
          <input className="input mono" placeholder="SECRET_NAME, OTHER_NAME" value={secrets} autoComplete="off"
            pattern="[A-Za-z0-9_, ]*" title="Enter secret names only" onChange={(e) => setSecrets(e.target.value)} />
          <span className="hint">Names only. InstaBox supplies the values through its proxy. This machine is visible in your workspace. Its port is private.</span>
        </label>}
        {caps.gpu && <label className="field">
          <span className="section-title">GPU</span>
          <select className="input" value={gpu} onChange={(e) => setGpu(e.target.value)}>
            <option value="">CPU only</option>
            {["T4", "L4", "A10G", "A100", "H100"].map((model) => <option key={model}>{model}</option>)}
          </select>
        </label>}
        {showSize && <fieldset className="field">
          <legend className="section-title">Size</legend>
          <div className="sizes" role="radiogroup">
            {state.sizes.map((s) => (
              <label key={s.id} className={`card size${size === s.id ? " is-on" : ""}`}>
                <input type="radio" name="size" value={s.id} checked={size === s.id} onChange={() => setSize(s.id)} />
                {specs ? <span className="size-name">{specs[s.id === "small" ? 0 : 1]}</span> : <>
                  <span className="size-name capitalize">{s.id}</span>
                  <span className="size-spec">{s.spec}</span>
                  <span className="size-price">{hourly(s.hourly)} awake</span>
                </>}
              </label>
            ))}
          </div>
        </fieldset>}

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
          <span className="hint">Includes the current branch, local commits and .env files. Other uncommitted changes stay here.</span>
        </fieldset>
      </div>
      <div className="view-foot">
        <p className="foot-note">
          {rate === undefined ? provider.idleCost :
            hourly(rate) + " while awake · Disk " + money(state.diskMonthlyPerGb) + "/GB monthly, including sleep"}
        </p>
        <button type="submit" className="btn btn-primary btn-lg" disabled={!!problem}>
          {provider.id === "ssh" ? "Attach host" : "Create machine"}
        </button>
      </div>
    </form>
  );
}
