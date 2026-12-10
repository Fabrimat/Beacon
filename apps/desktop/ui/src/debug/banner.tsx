import type { DebugRequestResult } from "../api";
import { banner } from "./ctx";

/** The outcome of a debugger request (upstream's result banner): neutral until answered. */
export function RequestBanner({
  result,
  who,
  idle,
}: {
  result: DebugRequestResult | { error: string } | undefined;
  who: string;
  idle: string;
}) {
  const b = banner(result, who, idle);
  return (
    <div className={`request-result ${b.tone}`} role="status">
      <strong>{b.title}</strong>
      <div>
        {b.message.split(/\r?\n/).map((l, i) => (
          <div key={i}>{l}</div>
        ))}
      </div>
    </div>
  );
}
