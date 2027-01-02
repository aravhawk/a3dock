import { SizePicker } from "./SizePicker";
import { NativeSelect } from "./ui/native-select";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { Switch } from "./ui/switch";
import { Badge } from "./ui/badge";
import { currentProvider, sizingHint, type LaunchOptions } from "../cloud";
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
  const [selection, setSource] = useState(state.catalog.active || (state.template ? "@legacy" : ""));
  const [custom, setCustom] = useState("");
  const [base, setBase] = useState("");
  const source = selection === "@custom" || (selection === "@legacy" && state.template)
    || state.catalog.images.some((i) => i.reference === selection) ? selection : "";
  const portable = state.catalog.images.some((i) => i.reference === source && i.portable);
  const [secrets, setSecrets] = useState("");
  const [gpu, setGpu] = useState("");
  const [isPublic, setPublic] = useState(false);
  const image = source === "@custom" ? custom.trim() : source === "@legacy" ? "" : source;
  const taken = state.machines.map((m) => m.name);
  const [name, setName] = useState(() => suggestName(taken));
  const [size, setSize] = useState<SizeId>("small");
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
        : source === "@custom" && !image ? "Enter a template reference"
        : null;

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!problem) onCreate({
      name, size, template: source === "@legacy", projects: picked,
      options: { template: image, ...(portable && base.trim() && { base: base.trim() }), secrets: secrets.trim().split(/[\s,]+/).filter(Boolean), gpu, ...(caps.publicAtCreation && isPublic && { public: true }) },
    });
  };

  return (
    <form className="view" onSubmit={submit}>
      <SubHeader title="New machine" onBack={onBack}>
        <Badge size="sm" variant="outline" className="provider-badge">{provider.name}</Badge>
      </SubHeader>
      <div className="view-body">
        <div className="field">
          <label className="section-title" htmlFor="machine-name">
            Name
          </label>
          <Input nativeInput size="compact"
            id="machine-name"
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
          <NativeSelect value={source} onChange={(e) => { setSource(e.target.value); setBase(""); }}>
            <option value="">Provider default</option>
            {state.template && <option value="@legacy">Earlier template · {shortDate(state.template.savedAt)}</option>}
            {state.catalog.images.map((i) => <option key={i.reference} value={i.reference}>{i.name}</option>)}
            <option value="@custom">Use another image…</option>
          </NativeSelect>
        </label>}
        {portable && <label className="field">
          <span className="section-title">Local base image (optional)</span>
          <Input nativeInput size="compact" font="mono" value={base} autoComplete="off" placeholder="Provider default"
            onChange={(e) => setBase(e.target.value)} />
          <span className="hint">Choose a trusted image in this account. Saved tools and any enrolled credentials apply on launch.</span>
        </label>}
        {source === "@custom" && <label className="field">
          <span className="section-title">{provider.template}</span>
          <Input nativeInput size="compact" font="mono" value={custom} autoComplete="off" onChange={(e) => setCustom(e.target.value)} />
          {provider.id === "instabox" && <span className="hint">Prefix a snapshot ID with “snapshot:”.</span>}
        </label>}
        {caps.secretProxy && <label className="field">
          <span className="section-title">Org Secrets (optional)</span>
          <Input nativeInput size="compact" font="mono" placeholder="SECRET_NAME, OTHER_NAME" value={secrets} autoComplete="off"
            pattern="[A-Za-z0-9_, ]*" title="Enter secret names only" onChange={(e) => setSecrets(e.target.value)} />
          <span className="hint">Names only. InstaBox supplies the values through its proxy. This machine is visible in your workspace. Its port is private.</span>
        </label>}
        {caps.gpu && <label className="field">
          <span className="section-title">GPU</span>
          <NativeSelect value={gpu} onChange={(e) => setGpu(e.target.value)}>
            <option value="">CPU only</option>
            {["T4", "L4", "A10G", "A100", "H100"].map((model) => <option key={model}>{model}</option>)}
          </NativeSelect>
        </label>}
        {caps.publicAtCreation && <label className="field">
          <span className="summary-line">
            <span className="section-title">Public address</span>
            <Switch aria-label="Public address" checked={isPublic} onCheckedChange={setPublic} />
          </span>
          <span className="hint">For outside MCP clients. It can’t be changed later, and anything this machine serves on 0.0.0.0 gets a public URL.</span>
        </label>}
        <fieldset className="field">
          <legend className="section-title">Size</legend>
          <SizePicker state={state} value={size} onChange={setSize} />
        </fieldset>

        <p className="hint">{sizingHint(provider)}</p>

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
          {rate == null || state.diskMonthlyPerGb == null ? provider.idleCost :
            hourly(rate) + " while awake · Disk " + money(state.diskMonthlyPerGb) + "/GB monthly, including sleep"}
        </p>
        <Button type="submit" disabled={!!problem}>
          Create machine
        </Button>
      </div>
    </form>
  );
}
