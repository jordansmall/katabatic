// Time wording as plain functions; tests/fixtures/durations.json is the table its tests check against.

export function compactDuration(seconds: number): string {
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor(seconds / 60) % 60;
  if (hours > 0) return `${hours}h ${String(minutes).padStart(2, '0')}m`;
  return minutes > 0 ? `${minutes}m` : `${seconds % 60}s`;
}
