import { agents as sectionMeta } from "../sectionMeta";
import React, { useCallback } from "react";
import { Button, Chip } from "../primitives";
import { SectionHeader } from "../SectionHeader";
import { useDraftField } from "../../hooks/useDraftField";
import type { AgentsConfig } from "../../../src/generated/AgentsConfig";
import type { LlmToolsConfig } from "../../../src/generated/LlmToolsConfig";
import { codingAgentIconName } from "../../../src/brand-icons";

interface NumberFieldProps {
  label: string;
  value: number;
  min: number;
  max: number;
  helperText: string;
  onCommit: (value: number) => void;
}

function parseBoundedInteger(text: string, min: number, max: number): number | null {
  const trimmed = text.trim();
  const n = Number(trimmed);
  if (trimmed === "" || !Number.isInteger(n) || n < min || n > max) {
    return null;
  }
  return n;
}

function NumberField({ label, value, min, max, helperText, onCommit }: NumberFieldProps) {
  const isValid = useCallback(
    (next: string) => parseBoundedInteger(next, min, max) !== null,
    [max, min],
  );
  const commit = useCallback(
    (next: string) => {
      const n = parseBoundedInteger(next, min, max);
      if (n !== null) {
        onCommit(n);
      }
    },
    [max, min, onCommit],
  );
  const draft = useDraftField(String(value), commit, isValid);
  return (
    <label className="op-field">
      <span className="op-field-label">{label}</span>
      <input className="op-field-input" type="number" min={min} max={max} {...draft} />
      <span className="op-field-helper">{helperText}</span>
    </label>
  );
}

interface CodingAgentsSectionProps {
  worktrees: boolean;
  agents: AgentsConfig;
  llm_tools: LlmToolsConfig;
  onUpdate: (section: string, key: string, value: unknown) => void;
  onDetectTools: () => void;
}

export function CodingAgentsSection({
  worktrees,
  agents,
  llm_tools,
  onUpdate,
  onDetectTools,
}: CodingAgentsSectionProps) {
  const maxParallel = agents.max_parallel;
  const generationTimeout = Number(agents.generation_timeout_secs);
  const stepTimeout = Number(agents.step_timeout);
  const silenceThreshold = Number(agents.silence_threshold);
  const detected = llm_tools.detected;
  const commitReserved = useCallback(
    (n: number) => onUpdate("agents", "cores_reserved", n),
    [onUpdate],
  );
  const commitPerRepo = useCallback(
    (n: number) => onUpdate("agents", "max_agents_per_repo", n),
    [onUpdate],
  );
  const commitMaxParallel = useCallback(
    (n: number) => onUpdate("agents", "max_parallel", n),
    [onUpdate],
  );
  const commitGenerationTimeout = useCallback(
    (n: number) => onUpdate("agents", "generation_timeout_secs", BigInt(n)),
    [onUpdate],
  );
  const commitStepTimeout = useCallback(
    (n: number) => onUpdate("agents", "step_timeout", BigInt(n)),
    [onUpdate],
  );
  const commitSilenceThreshold = useCallback(
    (n: number) => onUpdate("agents", "silence_threshold", BigInt(n)),
    [onUpdate],
  );

  return (
    <div className="op-mb-4">
      <SectionHeader meta={sectionMeta} />

      <div className="op-col op-settings-fields">
        <div>
          <p className="op-body2 op-text-secondary op-mb-05">Detected LLM Tools</p>
          <div className="op-row op-gap-1 op-wrap op-mb-1">
            {detected.length > 0 ? (
              detected.map((tool) => {
                const iconName = codingAgentIconName(tool.name);
                return (
                  <span
                    key={tool.name}
                    title={
                      tool.health_ok
                        ? tool.path
                        : `${tool.path} - health check failed; cannot launch`
                    }
                  >
                    <Chip
                      label={
                        <>
                          {iconName && (
                            <i aria-hidden="true" className={`op-brand-glyph opi-${iconName}`} />
                          )}
                          {`${tool.name} ${tool.version}`}
                        </>
                      }
                      color={!tool.health_ok ? "error" : tool.version_ok ? "default" : "warning"}
                    />
                  </span>
                );
              })
            ) : (
              <span className="op-body2 op-text-secondary">
                {llm_tools.detection_complete ? "No tools detected" : "Detection has not run"}
              </span>
            )}
          </div>
          <Button variant="outlined" size="small" onClick={onDetectTools}>
            {llm_tools.detection_complete ? "Scan again" : "Detect tools"}
          </Button>
        </div>

        <NumberField
          label="Max Parallel Agents"
          value={maxParallel}
          min={1}
          max={Number.MAX_SAFE_INTEGER}
          onCommit={commitMaxParallel}
          helperText="Maximum number of agents running simultaneously"
        />

        <NumberField
          label="Reserved CPU cores"
          value={agents.cores_reserved}
          min={0}
          max={Number.MAX_SAFE_INTEGER}
          onCommit={commitReserved}
          helperText="CPU cores kept free when scheduling agents"
        />
        {worktrees && (
          <NumberField
            label="Max agents per repository"
            value={agents.max_agents_per_repo}
            min={1}
            max={Number.MAX_SAFE_INTEGER}
            onCommit={commitPerRepo}
            helperText="Concurrent worktrees per repository"
          />
        )}
        <NumberField
          label="Generation Timeout (seconds)"
          value={generationTimeout}
          min={0}
          max={Number.MAX_SAFE_INTEGER}
          onCommit={commitGenerationTimeout}
          helperText="Timeout for each agent generation step"
        />

        <NumberField
          label="Step Timeout (seconds)"
          value={stepTimeout}
          min={0}
          max={Number.MAX_SAFE_INTEGER}
          onCommit={commitStepTimeout}
          helperText="Maximum seconds a step can run before timing out"
        />

        <NumberField
          label="tmux Silence Threshold (seconds)"
          value={silenceThreshold}
          min={0}
          max={Number.MAX_SAFE_INTEGER}
          onCommit={commitSilenceThreshold}
          helperText="Seconds of silence before considering agent awaiting input"
        />
      </div>
    </div>
  );
}
