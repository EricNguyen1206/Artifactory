import * as React from "react";
import type { AboutView } from "./channel";

export function About({ iconId, headline, version, commit }: AboutView): React.JSX.Element {
  return (
    <div>
      <div>{iconId}</div>
      <div>{headline}</div>
      <div>{version}</div>
      {commit === undefined ? null : <div>{commit}</div>}
    </div>
  );
}
