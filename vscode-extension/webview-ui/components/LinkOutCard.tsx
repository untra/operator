import { projects } from "./sectionMeta";
import React from "react";
import { Button, Card, CardContent } from "./primitives";
import { SectionHeader } from "./SectionHeader";

interface LinkOutCardProps {
  onOpen: () => void;
}

export function LinkOutCard({ onOpen }: LinkOutCardProps) {
  return (
    <div className="op-mb-4">
      <SectionHeader meta={projects} />
      <Card>
        <CardContent>
          <div className="op-row op-space-between op-gap-2">
            <Button variant="outlined" onClick={onOpen}>
              Open in Operator UI →
            </Button>
          </div>
        </CardContent>
      </Card>
    </div>
  );
}
