import { Ionicons } from '@expo/vector-icons';
import React, { useEffect, useRef, useState } from 'react';
import {
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  TextInput,
  View,
} from 'react-native';
import {
  FUNCTION_KEYS,
  INPUT_SENTINEL,
  QUICK_SHORTCUTS,
  SPANISH_QUICK_CHARS,
  SPECIAL_KEYS,
  charToKeyCode,
  computeIncrementalTextDiff,
} from '../protocol/keymap';
import { KeyCode } from '../protocol/types';
import { COLORS } from '../theme/colors';

interface KeyboardOverlayProps {
  visible: boolean;
  onClose: () => void;
  onKey: (code: KeyCode, pressed: boolean) => void;
  onKeyTap: (code: KeyCode) => void;
  onKeyCombo: (codes: KeyCode[]) => void;
  onSendText: (text: string) => void;
}

type StickyModKey = 'ControlLeft' | 'AltLeft' | 'ShiftLeft' | 'SuperLeft';

const STICKY_MODS: { code: StickyModKey; label: string }[] = [
  { code: 'ControlLeft', label: 'Ctrl' },
  { code: 'AltLeft', label: 'Alt' },
  { code: 'ShiftLeft', label: 'Shift' },
  { code: 'SuperLeft', label: 'Win' },
];

export const KeyboardOverlay: React.FC<KeyboardOverlayProps> = ({
  visible,
  onClose,
  onKey,
  onKeyTap,
  onKeyCombo,
  onSendText,
}) => {
  const inputRef = useRef<TextInput | null>(null);
  const bufferRef = useRef<string>(INPUT_SENTINEL);
  const [buffer, setBuffer] = useState<string>(INPUT_SENTINEL);
  const [showFnRow, setShowFnRow] = useState(false);
  const [stickyMods, setStickyMods] = useState<Record<StickyModKey, boolean>>({
    ControlLeft: false,
    AltLeft: false,
    ShiftLeft: false,
    SuperLeft: false,
  });

  const resetBuffer = () => {
    bufferRef.current = INPUT_SENTINEL;
    setBuffer(INPUT_SENTINEL);
  };

  useEffect(() => {
    if (visible) {
      resetBuffer();
      const t = setTimeout(() => inputRef.current?.focus(), 100);
      return () => clearTimeout(t);
    }
    return undefined;
  }, [visible]);

  if (!visible) return null;

  const activeModifiers = (): StickyModKey[] =>
    (Object.keys(stickyMods) as StickyModKey[]).filter((k) => stickyMods[k]);

  const hasShortcutModifier = (): boolean =>
    stickyMods.ControlLeft || stickyMods.AltLeft || stickyMods.SuperLeft;

  const releaseStickyMods = () => {
    const active = activeModifiers();
    if (active.length === 0) return;
    for (const mod of active) {
      onKey(mod, false);
    }
    setStickyMods({
      ControlLeft: false,
      AltLeft: false,
      ShiftLeft: false,
      SuperLeft: false,
    });
  };

  const toggleStickyMod = (code: StickyModKey) => {
    setStickyMods((prev) => {
      const nextVal = !prev[code];
      onKey(code, nextVal);
      return { ...prev, [code]: nextVal };
    });
  };

  const sendKeyWithSticky = (code: KeyCode) => {
    onKeyTap(code);
    releaseStickyMods();
  };

  const emitTypedText = (rawText: string) => {
    if (!rawText) return;

    // If Ctrl / Alt / Win is toggled on in the top bar (e.g. Ctrl + C), send physical KeyCode
    if (hasShortcutModifier()) {
      for (const ch of Array.from(rawText)) {
        const mapped = charToKeyCode(ch);
        if (mapped) {
          onKeyTap(mapped.code);
        }
      }
      releaseStickyMods();
      return;
    }

    const normalized = rawText
      .replace(/[\u2018\u2019]/g, "'")
      .replace(/[\u201C\u201D]/g, '"')
      .replace(/[\u2013\u2014]/g, '-');
    const effective = stickyMods.ShiftLeft
      ? normalized.toUpperCase()
      : normalized;
    if (stickyMods.ShiftLeft) {
      releaseStickyMods();
    }

    // Split on newlines so Enter always triggers an actual Enter key press
    const parts = effective.split(/\r\n|\n|\r/);
    for (let i = 0; i < parts.length; i++) {
      const part = parts[i]!;
      if (part.length > 0) {
        onSendText(part);
      }
      if (i < parts.length - 1) {
        onKeyTap('Enter');
      }
    }
  };

  const handleTextChange = (nextText: string) => {
    const prevText = bufferRef.current;
    const { backspaces, inserted } = computeIncrementalTextDiff(
      prevText,
      nextText,
    );

    for (let i = 0; i < backspaces; i++) {
      sendKeyWithSticky('Backspace');
    }

    if (inserted.length > 0) {
      emitTypedText(inserted);
    }

    // Keep invisible sentinel replenished without interrupting active word composition
    if (
      nextText.length < 3 ||
      inserted.includes('\n') ||
      (nextText.length > 64 && nextText.endsWith(' '))
    ) {
      resetBuffer();
    } else {
      bufferRef.current = nextText;
      setBuffer(nextText);
    }
  };

  const handleKeyPress = (key: string) => {
    if (key === 'Backspace' && bufferRef.current.length === 0) {
      sendKeyWithSticky('Backspace');
      resetBuffer();
    } else if (key === 'Enter') {
      sendKeyWithSticky('Enter');
      resetBuffer();
    }
  };

  const handleClose = () => {
    releaseStickyMods();
    resetBuffer();
    inputRef.current?.blur();
    onClose();
  };

  return (
    <KeyboardAvoidingView
      behavior={Platform.OS === 'ios' ? 'padding' : 'height'}
      style={styles.wrapper}
      pointerEvents="box-none"
    >
      <View style={styles.panel}>
        {/* Row 1: Modifiers + Spanish Quick Symbols + Shortcuts + Close */}
        <View style={styles.topBar}>
          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            keyboardShouldPersistTaps="always"
            contentContainerStyle={styles.rowContent}
          >
            {STICKY_MODS.map((m) => {
              const active = stickyMods[m.code];
              return (
                <Pressable
                  key={m.code}
                  onPress={() => toggleStickyMod(m.code)}
                  style={[styles.keyBtn, active && styles.keyBtnActive]}
                >
                  <Text
                    style={[
                      styles.keyText,
                      active && styles.keyTextActive,
                    ]}
                  >
                    {m.label}
                  </Text>
                </Pressable>
              );
            })}

            <View style={styles.divider} />

            {SPANISH_QUICK_CHARS.map((ch) => (
              <Pressable
                key={ch}
                onPress={() => emitTypedText(ch)}
                style={({ pressed }) => [
                  styles.keyBtn,
                  pressed && styles.keyBtnPressed,
                ]}
              >
                <Text style={styles.keyText}>{ch}</Text>
              </Pressable>
            ))}

            <View style={styles.divider} />

            {QUICK_SHORTCUTS.map((sc) => (
              <Pressable
                key={sc.id}
                onPress={() => {
                  releaseStickyMods();
                  onKeyCombo(sc.codes);
                }}
                style={({ pressed }) => [
                  styles.shortcutBtn,
                  pressed && styles.keyBtnPressed,
                ]}
              >
                <Text style={styles.shortcutText}>{sc.label}</Text>
              </Pressable>
            ))}
          </ScrollView>

          <Pressable onPress={handleClose} style={styles.closeBtn}>
            <Ionicons name="chevron-down" size={20} color={COLORS.text} />
          </Pressable>
        </View>

        {/* Row 2: Special keys, Arrow keys, F-keys toggle, Soft keyboard capture */}
        <View style={styles.secondBar}>
          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            keyboardShouldPersistTaps="always"
            contentContainerStyle={styles.rowContent}
          >
            <Pressable
              onPress={() => setShowFnRow((v) => !v)}
              style={[styles.keyBtn, showFnRow && styles.keyBtnActive]}
            >
              <Text
                style={[styles.keyText, showFnRow && styles.keyTextActive]}
              >
                F1-12
              </Text>
            </Pressable>

            {SPECIAL_KEYS.map((k) => (
              <Pressable
                key={k.code}
                onPress={() => sendKeyWithSticky(k.code)}
                style={({ pressed }) => [
                  styles.keyBtn,
                  pressed && styles.keyBtnPressed,
                ]}
              >
                <Text style={styles.keyText}>{k.label}</Text>
              </Pressable>
            ))}

            <View style={styles.divider} />

            <Pressable
              onPress={() => sendKeyWithSticky('ArrowLeft')}
              style={styles.arrowBtn}
            >
              <Ionicons name="arrow-back" size={14} color={COLORS.text} />
            </Pressable>
            <Pressable
              onPress={() => sendKeyWithSticky('ArrowUp')}
              style={styles.arrowBtn}
            >
              <Ionicons name="arrow-up" size={14} color={COLORS.text} />
            </Pressable>
            <Pressable
              onPress={() => sendKeyWithSticky('ArrowDown')}
              style={styles.arrowBtn}
            >
              <Ionicons name="arrow-down" size={14} color={COLORS.text} />
            </Pressable>
            <Pressable
              onPress={() => sendKeyWithSticky('ArrowRight')}
              style={styles.arrowBtn}
            >
              <Ionicons name="arrow-forward" size={14} color={COLORS.text} />
            </Pressable>

            <Pressable
              onPress={() => {
                sendKeyWithSticky('Enter');
                resetBuffer();
              }}
              style={[styles.keyBtn, { backgroundColor: COLORS.primaryMuted }]}
            >
              <Text style={[styles.keyText, { color: COLORS.primary }]}>
                Enter
              </Text>
            </Pressable>
          </ScrollView>

          {/* Native Spanish keyboard capture input (zero-width sentinel + no smart-quote mangling) */}
          <TextInput
            ref={inputRef}
            value={buffer}
            onChangeText={handleTextChange}
            onKeyPress={(e) => handleKeyPress(e.nativeEvent.key)}
            onSubmitEditing={() => {
              sendKeyWithSticky('Enter');
              resetBuffer();
            }}
            autoCapitalize="none"
            autoCorrect={false}
            spellCheck={false}
            autoComplete="off"
            importantForAutofill="no"
            blurOnSubmit={false}
            caretHidden
            placeholder="Teclado ES..."
            placeholderTextColor={COLORS.textMuted}
            style={styles.captureInput}
          />
        </View>

        {/* Optional Row 3: F1 - F12 */}
        {showFnRow && (
          <ScrollView
            horizontal
            showsHorizontalScrollIndicator={false}
            keyboardShouldPersistTaps="always"
            contentContainerStyle={[styles.rowContent, { paddingTop: 6 }]}
          >
            {FUNCTION_KEYS.map((fk) => (
              <Pressable
                key={fk.code}
                onPress={() => sendKeyWithSticky(fk.code)}
                style={({ pressed }) => [
                  styles.keyBtn,
                  pressed && styles.keyBtnPressed,
                ]}
              >
                <Text style={styles.keyText}>{fk.label}</Text>
              </Pressable>
            ))}
          </ScrollView>
        )}
      </View>
    </KeyboardAvoidingView>
  );
};

const styles = StyleSheet.create({
  wrapper: {
    position: 'absolute',
    left: 0,
    right: 0,
    bottom: 0,
  },
  panel: {
    backgroundColor: COLORS.surfaceGlass,
    borderTopWidth: 1,
    borderColor: COLORS.borderSubtle,
    paddingHorizontal: 10,
    paddingVertical: 8,
    gap: 6,
  },
  topBar: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 6,
  },
  secondBar: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 8,
  },
  rowContent: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 6,
  },
  divider: {
    width: 1,
    height: 20,
    backgroundColor: COLORS.border,
    marginHorizontal: 2,
  },
  keyBtn: {
    backgroundColor: COLORS.surfaceElevated,
    borderWidth: 1,
    borderColor: COLORS.border,
    borderRadius: 8,
    paddingHorizontal: 10,
    paddingVertical: 6,
  },
  keyBtnActive: {
    backgroundColor: COLORS.primaryMuted,
    borderColor: COLORS.primary,
  },
  keyBtnPressed: {
    backgroundColor: COLORS.primaryMuted,
  },
  keyText: { color: COLORS.text, fontSize: 12, fontWeight: '700' },
  keyTextActive: { color: COLORS.primary },
  shortcutBtn: {
    backgroundColor: 'rgba(14, 165, 233, 0.14)',
    borderWidth: 1,
    borderColor: 'rgba(56, 189, 248, 0.3)',
    borderRadius: 8,
    paddingHorizontal: 9,
    paddingVertical: 6,
  },
  shortcutText: { color: COLORS.primary, fontSize: 12, fontWeight: '700' },
  arrowBtn: {
    backgroundColor: COLORS.surfaceElevated,
    borderWidth: 1,
    borderColor: COLORS.border,
    borderRadius: 8,
    width: 32,
    height: 30,
    alignItems: 'center',
    justifyContent: 'center',
  },
  closeBtn: {
    width: 34,
    height: 30,
    borderRadius: 8,
    backgroundColor: COLORS.surfaceElevated,
    alignItems: 'center',
    justifyContent: 'center',
  },
  captureInput: {
    width: 96,
    height: 32,
    backgroundColor: COLORS.bg,
    borderWidth: 1,
    borderColor: COLORS.primary,
    borderRadius: 8,
    paddingHorizontal: 8,
    color: 'transparent',
    fontSize: 12,
  },
});
