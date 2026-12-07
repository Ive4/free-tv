import type { ReactNode } from "react";

export function Setting({ icon, title, description, children, remoteConfirm }: {
  icon: ReactNode;
  title: string;
  description?: ReactNode;
  children?: ReactNode;
  remoteConfirm?: boolean;
}) {
  return <span className="flex items-center gap-3 px-3.5 py-3" data-icon-trigger data-tv-remote-confirm={remoteConfirm}>
    <span className="shrink-0 w-8 h-8 rounded-full bg-s3 flex items-center justify-center text-primary">{icon}</span>
    <span className="flex-1 min-w-0">
      <span className="block text-[12.5px] text-on">{title}</span>
      {description && <span className="block text-[10.5px] text-mut">{description}</span>}
    </span>
    {children && <span className="shrink-0 flex">{children}</span>}
  </span>;
}
