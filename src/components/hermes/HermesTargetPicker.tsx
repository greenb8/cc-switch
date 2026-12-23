import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { FolderSearch, Plus, Trash2 } from "lucide-react";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  useAddHermesCustomTarget,
  useHermesTargets,
  useRemoveHermesCustomTarget,
} from "@/hooks/useHermes";
import { settingsApi } from "@/lib/api/settings";
import type { HermesTarget } from "@/types";
import { extractErrorMessage } from "@/utils/errorUtils";

/** What the user changed. A field that is absent keeps what is saved. */
export interface HermesTargetChoice {
  /** New providers only: also write to the home CC Switch manages (default true). */
  addToPrimary?: boolean;
  /** Folders of all ticked extra targets. */
  extra?: string[];
}

interface HermesTargetPickerProps {
  /** The saved provider being edited; absent when adding one. */
  providerId?: string;
  value: HermesTargetChoice;
  onChange: (value: HermesTargetChoice) => void;
}

const folderName = (path: string) =>
  path.split(/[\\/]/).filter(Boolean).at(-1) ?? "";

export function HermesTargetPicker({
  providerId,
  value,
  onChange,
}: HermesTargetPickerProps) {
  const { t } = useTranslation();
  const id = useId();
  const { data: targets = [], error } = useHermesTargets(providerId);
  const removeCustom = useRemoveHermesCustomTarget();
  const [isAdding, setIsAdding] = useState(false);
  const [removing, setRemoving] = useState<HermesTarget | null>(null);
  const [replacing, setReplacing] = useState<HermesTarget | null>(null);

  const ticked =
    value.extra ??
    targets.filter((target) => target.selected).map((target) => target.path);

  const isChecked = (target: HermesTarget) => {
    if (target.kind !== "primary") return ticked.includes(target.path);
    return providerId
      ? target.status === "added" || target.status === "differs"
      : (value.addToPrimary ?? true);
  };

  const setExtra = (target: HermesTarget, checked: boolean) =>
    onChange({
      ...value,
      extra: checked
        ? [...ticked, target.path]
        : ticked.filter((path) => path !== target.path),
    });

  const toggle = (target: HermesTarget, checked: boolean) => {
    if (target.kind === "primary") {
      onChange({ ...value, addToPrimary: checked });
      return;
    }
    // The folder has its own entry with this key: ticking it takes that entry over.
    const takesOver =
      checked &&
      !target.selected &&
      (target.status === "added" || target.status === "differs");
    if (takesOver) setReplacing(target);
    else setExtra(target, checked);
  };

  const confirmRemove = () => {
    if (!removing) return;
    const { path } = removing;
    setRemoving(null);
    removeCustom.mutate(path, {
      onSuccess: () => {
        if (value.extra) {
          onChange({
            ...value,
            extra: value.extra.filter((ticked) => ticked !== path),
          });
        }
      },
    });
  };

  return (
    <div
      role="group"
      aria-labelledby={`${id}-title`}
      className="space-y-3 border-l border-border pl-3"
    >
      <div className="space-y-1">
        <Label id={`${id}-title`}>{t("hermes.targets.title")}</Label>
        <p className="text-xs text-fg-2">{t("hermes.targets.hint")}</p>
      </div>

      {error && (
        <p className="text-xs text-danger-text">
          {t("hermes.targets.loadFailed", {
            error: extractErrorMessage(error),
          })}
        </p>
      )}

      <ul className="space-y-2">
        {targets.map((target, index) => {
          const checked = isChecked(target);
          const isPrimary = target.kind === "primary";
          const inputId = `${id}-target-${index}`;
          return (
            <li key={target.path} className="flex items-start gap-2.5">
              <Checkbox
                id={inputId}
                className="mt-0.5"
                checked={checked}
                aria-describedby={`${inputId}-detail`}
                // Saved providers join and leave the primary home with the card's own button.
                disabled={
                  isPrimary
                    ? Boolean(providerId)
                    : target.status === "unavailable" && !checked
                }
                onCheckedChange={(next) => toggle(target, next)}
              />
              <div className="min-w-0 flex-1">
                <Label htmlFor={inputId} className="cursor-pointer">
                  {target.name}
                </Label>
                <div id={`${inputId}-detail`} className="text-xs text-fg-2">
                  <p className="break-all font-mono">{target.path}</p>
                  {(providerId || target.status === "unavailable") && (
                    <p
                      className={
                        target.status === "differs" ||
                        target.status === "unavailable"
                          ? "text-warning-text"
                          : undefined
                      }
                    >
                      {t(`hermes.targets.status.${target.status}`)}
                    </p>
                  )}
                  {isPrimary && providerId && (
                    <p>{t("hermes.targets.primaryHint")}</p>
                  )}
                </div>
              </div>
              {target.kind === "custom" && (
                <Button
                  type="button"
                  variant="ghost"
                  size="icon"
                  aria-label={t("hermes.targets.remove", { name: target.name })}
                  onClick={() => setRemoving(target)}
                >
                  <Trash2 className="h-4 w-4" />
                </Button>
              )}
            </li>
          );
        })}
      </ul>

      {isAdding ? (
        <CustomTargetForm onClose={() => setIsAdding(false)} />
      ) : (
        <Button
          type="button"
          variant="neutral"
          size="compact"
          onClick={() => setIsAdding(true)}
        >
          <Plus className="h-4 w-4" />
          {t("hermes.targets.addCustom")}
        </Button>
      )}

      <ConfirmDialog
        isOpen={removing !== null}
        title={t("hermes.targets.removeTitle")}
        message={t("hermes.targets.removeMessage", { name: removing?.name })}
        confirmText={t("hermes.targets.removeConfirm")}
        onConfirm={confirmRemove}
        onCancel={() => setRemoving(null)}
      />
      <ConfirmDialog
        isOpen={replacing !== null}
        title={t("hermes.targets.replaceTitle")}
        message={t("hermes.targets.replaceMessage", { name: replacing?.name })}
        confirmText={t("hermes.targets.replaceConfirm")}
        onConfirm={() => {
          if (replacing) setExtra(replacing, true);
          setReplacing(null);
        }}
        onCancel={() => setReplacing(null)}
      />
    </div>
  );
}

function CustomTargetForm({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation();
  const id = useId();
  const add = useAddHermesCustomTarget();
  const [path, setPath] = useState("");
  const [name, setName] = useState("");

  const browse = async () => {
    const picked = await settingsApi.pickDirectory(path || undefined);
    if (!picked) return;
    setPath(picked);
    setName((current) => current || folderName(picked));
  };

  const submit = () => {
    if (path.trim() && name.trim() && !add.isPending) {
      add.mutate({ name, path }, { onSuccess: onClose });
    }
  };

  return (
    // Sits inside the provider form: Enter must add the folder, not save the provider.
    <div
      className="space-y-3"
      onKeyDown={(event) => {
        if (
          event.key !== "Enter" ||
          !(event.target instanceof HTMLInputElement)
        )
          return;
        event.preventDefault();
        if (!event.nativeEvent.isComposing) submit();
      }}
    >
      <div className="space-y-1">
        <Label htmlFor={`${id}-path`}>{t("hermes.targets.path")}</Label>
        <div className="flex gap-2">
          <Input
            id={`${id}-path`}
            value={path}
            onChange={(event) => setPath(event.target.value)}
            placeholder={t("hermes.targets.pathPlaceholder")}
          />
          <Button
            type="button"
            variant="outline"
            size="icon"
            aria-label={t("settings.browseDirectory")}
            onClick={() => void browse()}
          >
            <FolderSearch className="h-4 w-4" />
          </Button>
        </div>
      </div>
      <div className="space-y-1">
        <Label htmlFor={`${id}-name`}>{t("hermes.targets.name")}</Label>
        <Input
          id={`${id}-name`}
          value={name}
          onChange={(event) => setName(event.target.value)}
        />
      </div>
      {add.error && (
        <p role="alert" className="text-xs text-danger-text">
          {extractErrorMessage(add.error)}
        </p>
      )}
      <div className="flex gap-2">
        <Button
          type="button"
          variant="neutral"
          size="compact"
          disabled={!path.trim() || !name.trim() || add.isPending}
          onClick={submit}
        >
          {t("common.add")}
        </Button>
        <Button
          type="button"
          variant="neutral"
          size="compact"
          onClick={onClose}
        >
          {t("common.cancel")}
        </Button>
      </div>
    </div>
  );
}
