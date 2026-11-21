import { useCallback, useEffect, useState } from "react";
import { rpc, ui, usePluginI18n } from "../host/runtime";
import { useScreenReady } from "../host/ready";

/** What `rpc.status` answers: the Goose server as the supervisor sees it. */
type Status = {
  state: "installing" | "starting" | "ready" | "error" | "waiting";
  goose_version: string;
  progress: number | null;
  error: string | null;
  workspace_root: string | null;
};

const TONE = { ready: "aqua", error: "rose", installing: "sky", starting: "sky", waiting: "amber" } as const;

export function Status() {
  const { t } = usePluginI18n();
  const { PageHeader, Panel, PanelHeader, Badge, KeyValue, ErrorState, Button } = ui();
  const [status, setStatus] = useState<Status | null>(null);
  const [error, setError] = useState<unknown>(null);

  const load = useCallback(() => {
    rpc<Status>("status").then((reply) => {
      setStatus(reply);
      setError(null);
    }, setError);
  }, []);

  useEffect(() => {
    load();
    const timer = setInterval(load, 3000);
    return () => clearInterval(timer);
  }, [load]);
  useScreenReady(status !== null || error !== null);

  if (error && !status) return <ErrorState title={t("status.title")} error={error} onRetry={load} />;

  return (
    <div className="pb-page">
      <PageHeader title={t("status.title")} subtitle={t("status.subtitle")} />
      {status === null ? (
        <p className="pb-muted">{t("status.loading")}</p>
      ) : (
        <Panel>
          <PanelHeader
            title={`Goose ${status.goose_version}`}
            actions={
              status.state === "error" ? (
                <Button size="sm" variant="outline" onClick={() => void rpc("retry").then(load)}>
                  {t("status.retry")}
                </Button>
              ) : undefined
            }
          />
          <dl className="pb-facts">
            <KeyValue label={t("status.state")}>
              <Badge tone={TONE[status.state]}>
                {t(`status.${status.state}`)}
                {status.state === "installing" && status.progress !== null ? ` ${status.progress}%` : ""}
              </Badge>
            </KeyValue>
            <KeyValue label={t("status.workspace")}>{status.workspace_root ?? t("status.none")}</KeyValue>
            {status.error && <KeyValue label={t("status.error")}>{status.error}</KeyValue>}
          </dl>
          <p className="pb-muted">{t("status.howto")}</p>
        </Panel>
      )}
    </div>
  );
}
