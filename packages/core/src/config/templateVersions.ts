import { createHash } from 'node:crypto';

// The installer and older CLIs stage the release template beside an existing template.yaml.
// Only switch between byte-identical shipped templates. Even a comment is a user edit.
const previousDefaults = new Set([
  'd600f3147fe636af98389bc040453ae3795a0f67d9441b24cfb2b8cb69e5f1ea', // v1.2.20–v1.3.0
  '0d9ac825710a9fecbc8d4402ac4c01933e4bdb36f1f3fee0d9db473426f5af77', // v1.4.0–v1.4.1
]);
const currentDefault = '351029b08f6b6881c1a85a8188298279efa7c19885c1dbec865bc92b259acdce';

function digest(source: string): string { return createHash('sha256').update(source).digest('hex'); }
export function isPreviousDefaultTemplate(source: string): boolean { return previousDefaults.has(digest(source)); }
export function isCurrentDefaultTemplate(source: string): boolean { return currentDefault === digest(source); }
