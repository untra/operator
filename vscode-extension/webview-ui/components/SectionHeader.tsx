import React from "react";
import { DOCS_BASE_URL, type SectionMeta } from "./sectionMeta";

interface SectionHeaderProps {
  meta: SectionMeta;
  actions?: React.ReactNode;
}

export function SectionHeader({ meta, actions }: SectionHeaderProps) {
  return (
    <div className="op-mb-2 op-section-heading">
      <div className="op-row op-space-between">
        <h2 id={meta.id} className="op-h6 op-mb-05">
          {meta.label}
        </h2>
        <div className="op-row op-gap-1">
          {actions}
          <a href={DOCS_BASE_URL + meta.docsPath}>Docs &#8599;</a>
        </div>
      </div>
      <p className="op-body1">{meta.summary}</p>
      <p className="op-caption op-text-secondary">{meta.description}</p>
      <hr className="op-divider" />
    </div>
  );
}
