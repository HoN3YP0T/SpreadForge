import type { ReactNode } from "react";

export function Panel({
  title,
  action,
  area,
  children,
}: {
  title: string;
  action?: ReactNode;
  area?: string;
  children: ReactNode;
}) {
  return (
    <div className="panel" style={area ? { gridArea: area } : undefined}>
      <div className="panel-header">
        <span className="panel-title">{title}</span>
        {action}
      </div>
      <div className="panel-body">{children}</div>
    </div>
  );
}
