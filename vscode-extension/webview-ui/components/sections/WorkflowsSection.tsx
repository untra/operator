import React from "react";
import type { CollectionResponse, IssueTypeSummary } from "../../types/messages";
import { Button } from "../primitives";
import { SectionHeader } from "../SectionHeader";
import { workflows } from "../sectionMeta";

interface WorkflowsSectionProps {
  apiReachable: boolean;
  collections: CollectionResponse[];
  issueTypes: IssueTypeSummary[];
  onOpenOperatorUi: (route: "issuetypes" | "new-workflow") => void;
}

export function WorkflowsSection({
  apiReachable,
  collections,
  issueTypes,
  onOpenOperatorUi,
}: WorkflowsSectionProps) {
  const browse = React.useCallback(() => onOpenOperatorUi("issuetypes"), [onOpenOperatorUi]);
  const create = React.useCallback(() => onOpenOperatorUi("new-workflow"), [onOpenOperatorUi]);
  return (
    <section className="op-mb-4">
      <SectionHeader meta={workflows} />
      {apiReachable ? (
        <>
          <p>Active collection: {collections.find((c) => c.is_active)?.name ?? "None"}</p>
          {issueTypes.length ? (
            <ul>
              {issueTypes.map((type) => (
                <li key={type.key}>
                  {type.key} · {type.name} · {type.stepCount}{" "}
                  {type.stepCount === 1 ? "step" : "steps"}
                </li>
              ))}
            </ul>
          ) : (
            <p>No workflows available.</p>
          )}
        </>
      ) : (
        <p>Connect to Operator to browse workflows.</p>
      )}
      <div className="op-row op-gap-1">
        <Button disabled={!apiReachable} onClick={browse}>
          Browse workflows
        </Button>
        <Button disabled={!apiReachable} onClick={create}>
          New workflow
        </Button>
      </div>
    </section>
  );
}
