import type { ComponentProps } from "react";
import { ModUpdateBatchAction, useModUpdateBatches } from "../ModUpdateBatchAction";

/**
 * The batch component with its own batch owner, for tests that exercise the
 * component alone. Production keeps the owner in the main screen instead.
 */
export function OwnedModUpdateBatchAction(props: Omit<ComponentProps<typeof ModUpdateBatchAction>, "batches">) {
  const batches = useModUpdateBatches(props.game);
  return <ModUpdateBatchAction {...props} batches={batches} />;
}
