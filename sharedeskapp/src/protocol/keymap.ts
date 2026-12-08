import { KeyCode } from './types';

export interface MappedCharKey {
  code: KeyCode;
  shift: boolean;
}

const CHAR_MAP: Record<string, MappedCharKey> = {
  ' ': { code: 'Space', shift: false },
  '\n': { code: 'Enter', shift: false },
  '\r': { code: 'Enter', shift: false },
  '\t': { code: 'Tab', shift: false },
  '-': { code: 'Minus', shift: false },
  _: { code: 'Minus', shift: true },
  '=': { code: 'Equal', shift: false },
  '+': { code: 'Equal', shift: true },
  '[': { code: 'BracketLeft', shift: false },
  '{': { code: 'BracketLeft', shift: true },
  ']': { code: 'BracketRight', shift: false },
  '}': { code: 'BracketRight', shift: true },
  '\\': { code: 'Backslash', shift: false },
  '|': { code: 'Backslash', shift: true },
  ';': { code: 'Semicolon', shift: false },
  ':': { code: 'Semicolon', shift: true },
  "'": { code: 'Quote', shift: false },
  '"': { code: 'Quote', shift: true },
  '`': { code: 'Grave', shift: false },
  '~': { code: 'Grave', shift: true },
  ',': { code: 'Comma', shift: false },
  '<': { code: 'Comma', shift: true },
  '.': { code: 'Period', shift: false },
  '>': { code: 'Period', shift: true },
  '/': { code: 'Slash', shift: false },
  '?': { code: 'Slash', shift: true },
  '!': { code: 'Digit1', shift: true },
  '@': { code: 'Digit2', shift: true },
  '#': { code: 'Digit3', shift: true },
  $: { code: 'Digit4', shift: true },
  '%': { code: 'Digit5', shift: true },
  '^': { code: 'Digit6', shift: true },
  '&': { code: 'Digit7', shift: true },
  '*': { code: 'Digit8', shift: true },
  '(': { code: 'Digit9', shift: true },
  ')': { code: 'Digit0', shift: true },
};

/**
 * Convert a single printable character from the mobile soft keyboard into
 * a ShareDesk `KeyCode` + Shift state. Returns `null` for unsupported non-ASCII chars.
 */
export function charToKeyCode(char: string): MappedCharKey | null {
  if (!char || char.length === 0) return null;
  const ch = char[0]!;

  if (ch >= 'a' && ch <= 'z') {
    return { code: ch.toUpperCase() as KeyCode, shift: false };
  }
  if (ch >= 'A' && ch <= 'Z') {
    return { code: ch as KeyCode, shift: true };
  }
  if (ch >= '0' && ch <= '9') {
    return { code: `Digit${ch}` as KeyCode, shift: false };
  }

  return CHAR_MAP[ch] ?? null;
}

/**
 * Zero-width sentinel prefix kept inside the mobile capture `<TextInput>` so:
 * 1. Pressing Backspace on an empty line is always detected via `onChangeText` (no real `' '` space
 *    that would trick Android Gboard into auto-accepting predictive word completions!).
 * 2. Incremental prefix-diffing handles Spanish `ñ`, accents (`áéíóú`), dead-key replacements,
 *    and predictive suggestion chips cleanly without race conditions.
 */
export const INPUT_SENTINEL = '\u200B\u200B\u200B\u200B\u200B\u200B\u200B\u200B';

export interface IncrementalTextDiff {
  backspaces: number;
  inserted: string;
}

export function computeIncrementalTextDiff(
  prev: string,
  next: string,
): IncrementalTextDiff {
  const prevChars = Array.from(prev);
  const nextChars = Array.from(next);

  let prefix = 0;
  while (
    prefix < prevChars.length &&
    prefix < nextChars.length &&
    prevChars[prefix] === nextChars[prefix]
  ) {
    prefix += 1;
  }

  const backspaces = prevChars.length - prefix;
  const inserted = nextChars
    .slice(prefix)
    .join('')
    .replace(/\u200B/g, '');

  return { backspaces, inserted };
}

export const SPANISH_QUICK_CHARS: string[] = [
  'ñ',
  'Ñ',
  '@',
  '-',
  '_',
  '/',
  '?',
  '¿',
  '¡',
  '\\',
  '|',
  '~',
  '€',
];

export interface ShortcutCombo {
  id: string;
  label: string;
  codes: KeyCode[];
}

export const QUICK_SHORTCUTS: ShortcutCombo[] = [
  { id: 'copy', label: 'Ctrl+C', codes: ['ControlLeft', 'C'] },
  { id: 'paste', label: 'Ctrl+V', codes: ['ControlLeft', 'V'] },
  { id: 'cut', label: 'Ctrl+X', codes: ['ControlLeft', 'X'] },
  { id: 'undo', label: 'Ctrl+Z', codes: ['ControlLeft', 'Z'] },
  { id: 'all', label: 'Ctrl+A', codes: ['ControlLeft', 'A'] },
  { id: 'save', label: 'Ctrl+S', codes: ['ControlLeft', 'S'] },
  { id: 'alttab', label: 'Alt+Tab', codes: ['AltLeft', 'Tab'] },
  { id: 'altf4', label: 'Alt+F4', codes: ['AltLeft', 'F4'] },
  { id: 'cad', label: 'Ctrl+Alt+Del', codes: ['ControlLeft', 'AltLeft', 'Delete'] },
];

export const SPECIAL_KEYS: { label: string; code: KeyCode }[] = [
  { label: 'Esc', code: 'Escape' },
  { label: 'Tab', code: 'Tab' },
  { label: 'Del', code: 'Delete' },
  { label: 'Ins', code: 'Insert' },
  { label: 'Home', code: 'Home' },
  { label: 'End', code: 'End' },
  { label: 'PgUp', code: 'PageUp' },
  { label: 'PgDn', code: 'PageDown' },
  { label: 'PrtSc', code: 'PrintScreen' },
];

export const FUNCTION_KEYS: { label: string; code: KeyCode }[] = [
  { label: 'F1', code: 'F1' },
  { label: 'F2', code: 'F2' },
  { label: 'F3', code: 'F3' },
  { label: 'F4', code: 'F4' },
  { label: 'F5', code: 'F5' },
  { label: 'F6', code: 'F6' },
  { label: 'F7', code: 'F7' },
  { label: 'F8', code: 'F8' },
  { label: 'F9', code: 'F9' },
  { label: 'F10', code: 'F10' },
  { label: 'F11', code: 'F11' },
  { label: 'F12', code: 'F12' },
];

