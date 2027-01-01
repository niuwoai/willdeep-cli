import type { ComponentPropsWithoutRef } from "react";
import "../../crates/willdeep-cli/assets/controls/app-select.css";
import "../../crates/willdeep-cli/assets/controls/app-select.js";

type Props = Omit<ComponentPropsWithoutRef<"select">, "multiple" | "size"> & { compact?: boolean };

export function AppSelect({ compact, className, ...props }: Props) {
  const classes = ["wd-select", compact && "compact", className].filter(Boolean).join(" ");
  return <select {...props} className={classes} />;
}
