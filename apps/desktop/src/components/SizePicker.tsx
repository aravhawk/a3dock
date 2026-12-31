import { currentProvider, sizeSpec } from "../cloud";
import { hourlyLabel } from "../machine";
import type { SizeId, UiState } from "../types";
import { Radio, RadioGroup } from "./ui/radio-group";

export function SizePicker({ state, value, onChange, disabled, workload }: {
  state: UiState;
  value: SizeId | null;
  onChange: (size: SizeId) => void;
  disabled?: boolean;
  workload?: boolean;
}) {
  const provider = currentProvider(state);
  return (
    <RadioGroup className="sizes" name="size" aria-label="Size" disabled={disabled}
      value={value} onValueChange={(id) => onChange(id as SizeId)}>
      {state.sizes.map((s) => (
        <label key={s.id} className="card size">
          <span className="size-name capitalize"><Radio value={s.id} />{s.id}</span>
          <span className="size-spec">{sizeSpec(provider, s, workload)}{!workload && s.diskGb ? ` · ${s.diskGb} GB disk` : ""}</span>
          {hourlyLabel(s, state.settings.hourlyRate) && <span className="size-price">{hourlyLabel(s, state.settings.hourlyRate)} awake</span>}
        </label>
      ))}
    </RadioGroup>
  );
}
