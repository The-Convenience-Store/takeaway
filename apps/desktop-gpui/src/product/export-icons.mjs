// Exports the settings and onboarding Hugeicons as SVGs.
// node apps/desktop-gpui/src/product/export-icons.mjs
import {
  AlertCircleIcon,
  ArrowDown01Icon,
  ArrowRight01Icon,
  ArrowRight02Icon,
  AudioWaveformIcon,
  BellIcon,
  BookOpen01Icon,
  CancelCircleIcon,
  ChartLineData01Icon,
  CheckIcon,
  CheckmarkCircle02Icon,
  CodeIcon,
  CopyIcon,
  CreditCardIcon,
  Cursor01Icon,
  Download01Icon,
  ExternalLinkIcon,
  GitMergeIcon,
  GitPullRequestIcon,
  LoaderCircleIcon,
  LockPasswordIcon,
  Message01Icon,
  Mic01Icon,
  PlusIcon,
  RadioButtonIcon,
  RefreshIcon,
  Settings02Icon,
  ShieldCheckIcon,
  SparkleIcon,
  Sun01Icon,
  TrashIcon,
  TriangleAlertIcon,
  UserIcon,
  Video01Icon,
  VolumeHighIcon,
  XIcon,
} from "@hugeicons/core-free-icons";
import { writeFileSync } from "node:fs";

const escape = (value) =>
  String(value)
    .replaceAll("&", "&amp;")
    .replaceAll('"', "&quot;")
    .replaceAll("<", "&lt;");
const BOLD = new Set();
for (const [name, data] of Object.entries({
  AlertCircleIcon,
  ArrowDown01Icon,
  ArrowRight01Icon,
  ArrowRight02Icon,
  AudioWaveformIcon,
  BellIcon,
  BookOpen01Icon,
  CancelCircleIcon,
  ChartLineData01Icon,
  CheckIcon,
  CheckmarkCircle02Icon,
  CodeIcon,
  CopyIcon,
  CreditCardIcon,
  Cursor01Icon,
  Download01Icon,
  ExternalLinkIcon,
  GitMergeIcon,
  GitPullRequestIcon,
  LoaderCircleIcon,
  LockPasswordIcon,
  Message01Icon,
  Mic01Icon,
  PlusIcon,
  RadioButtonIcon,
  RefreshIcon,
  Settings02Icon,
  ShieldCheckIcon,
  SparkleIcon,
  Sun01Icon,
  TrashIcon,
  TriangleAlertIcon,
  UserIcon,
  Video01Icon,
  VolumeHighIcon,
  XIcon,
})) {
  const elements = data
    .map(
      ([tag, attrs]) =>
        `<${tag} ${Object.entries(attrs)
          .filter(([key]) => key !== "key")
          .map(
            ([key, value]) =>
              `${key.replace(/[A-Z]/g, (letter) => `-${letter.toLowerCase()}`)}="${escape(value)}"`,
          )
          .join(" ")} />`,
    )
    .join("");
  // `weight="bold"` icons use a 2px stroke instead of the regular 1.5px.
  for (const [suffix, width] of BOLD.has(name)
    ? [
        ["", 1.5],
        ["Bold", 2],
      ]
    : [["", 1.5]]) {
    writeFileSync(
      new URL(`./icons/${name}${suffix}.svg`, import.meta.url),
      `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="${width}" stroke-linecap="round" stroke-linejoin="round">${elements}</svg>\n`,
    );
  }
}
