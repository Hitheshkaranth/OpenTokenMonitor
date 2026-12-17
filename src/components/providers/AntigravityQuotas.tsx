import ResetCountdown from '@/components/meters/ResetCountdown';
import LimitEta, { forecastFor } from '@/components/meters/LimitEta';
import { UsageSnapshot } from '@/types';
import { useUsageStore } from '@/stores/usageStore';
import { arcColor } from '@/components/meters/WidgetGauge';

type Props = { snapshot: UsageSnapshot };

/** Subscription quota is percent-only: never derive token counts from it. */
export default function AntigravityQuotas({ snapshot }: Props) {
  const forecasts = useUsageStore((s) => s.forecasts.antigravity);
  const groups = new Map<string, typeof snapshot.windows>();
  for (const window of snapshot.windows) {
    const name = window.group || 'Antigravity';
    groups.set(name, [...(groups.get(name) || []), window]);
  }
  if (!groups.size) return <span>Quota unavailable</span>;
  return <div className="antigravity-quotas">
    {snapshot.stale && <span className="antigravity-stale" title={`Last verified ${new Date(snapshot.fetched_at).toLocaleString()}`}>STALE</span>}
    {Array.from(groups, ([name, windows]) => <section className="antigravity-quota-group" key={name}>
      <h4>{name}</h4>
      <div className="antigravity-quota-tiles">
        {['five_hour', 'weekly'].map((type) => {
          const quota = windows.find((w) => w.window_type === type);
          if (!quota) return <div className="overview-card-window antigravity-quota-tile" key={type}><span className="widget-provider-window-label">{type === 'five_hour' ? '5H' : 'WK'}</span><strong className="antigravity-quota-state">UNAVAILABLE</strong></div>;
          const pct = Math.max(0, Math.min(100, quota.utilization));
          const label = type === 'five_hour' ? '5H' : 'WK';
          const forecast = forecastFor(forecasts, quota);
          return <div className="overview-card-window antigravity-quota-tile" key={quota.quota_id || type} title={`${pct.toFixed(2)}% consumed · ${(100-pct).toFixed(2)}% remaining`}>
            <div className="overview-card-window-head"><span className="widget-provider-window-label">{label}</span><strong className="overview-card-pct" style={{ color: quota.disabled ? 'var(--text-tertiary)' : arcColor(pct) }}>{quota.disabled ? '—' : `${pct.toFixed(0)}%`}</strong></div>
            <span className={`antigravity-quota-state ${quota.disabled ? 'disabled' : pct >= 100 ? 'exhausted' : ''}`}>{quota.disabled ? 'DISABLED' : pct >= 100 ? 'EXHAUSTED' : `${(100-pct).toFixed(1)}% LEFT`}</span>
            <span className="antigravity-reset" title={quota.resets_at ? new Date(quota.resets_at).toLocaleString() : 'Reset time unavailable'}>{quota.disabled ? '—' : quota.resets_at ? <ResetCountdown resetsAt={quota.resets_at} /> : 'RESET UNKNOWN'}</span>
            {!quota.disabled && <LimitEta forecast={forecast} className="overview-card-reset" />}
          </div>;
        })}
      </div>
    </section>)}
  </div>;
}
