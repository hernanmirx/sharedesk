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
  QUICK_SHORTCUTS,
  SPECIAL_KEYS,
  charToKeyCode,
} from '../protocol/keymap';
import { KeyCode } from '../protocol/types';
import { COLORS } from '../theme/colors';

interface KeyboardOverlayProps {
  visible: boolean;
  onClose: () => void;
  onKey: (code: KeyCode, pressed: boolean) => void;
  onKeyTap: (code: KeyCode) => void;
  onKeyCombo: (codes: KeyCode[]) => void;
  onSendClipboardText: (text: string) => void;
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
  onSendClipboardText,
}) => {
  const inputRef = useRef<TextInput | null>(null);
  const [buffer, setBuffer] = useState(' ');
  const [showFnRow, setShowFnRow] = useState(false);
  const [stickyMods, setStickyMods] = useState<Record<StickyModKey, boolean>>({
    ControlLeft: false,
    AltLeft: false,
    ShiftLeft: false,
    SuperLeft: false,
  });

  useEffect(() => {
    if (visible) {
      const t = setTimeout(() => inputRef.current?.focus(), 100);
      return () => clearTimeout(t);
    }
    return undefined;
  }, [visible]);

  if (!visible) return null;

  const activeModifiers = (): StickyModKey[] =>
    (Object.keys(stickyMods) as StickyModKey[]).filter((k) => stickyMods[k]);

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

  const handleTextChange = (nextText: string) => {
    // Keep a single sentinel space so Backspace can always be detected reliably
    if (nextText.length < buffer.length) {
      const count = buffer.length - nextText.length;
      for (let i = 0; i < count; i++) {
        sendKeyWithSticky('Backspace');
      }
      setBuffer(' ');
      return;
    }

    const added = nextText.slice(buffer.length);
    for (const ch of added) {
      const mapped = charToKeyCode(ch);
      if (mapped) {
        const needsShift = mapped.shift && !stickyMods.ShiftLeft;
        if (needsShift) onKey('ShiftLeft', true);
        onKeyTap(mapped.code);
        if (needsShift) onKey('ShiftLeft', false);
        releaseStickyMods();
      } else if (ch.trim().length > 0) {
        // Fallback for accented / Unicode characters: send via remote clipboard
        onSendClipboardText(ch);
      }
    }
    setBuffer(' ');
  };

  const handleKeyPress = (key: string) => {
    if (key === 'Backspace') {
      sendKeyWithSticky('Backspace');
    } else if (key === 'Enter') {
      sendKeyWithSticky('Enter');
    }
  };

  const handleClose = () => {
    releaseStickyMods();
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
        {/* Row 1: Modifiers + Quick Shortcuts + Close */}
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
              onPress={() => sendKeyWithSticky('Enter')}
              style={[styles.keyBtn, { backgroundColor: COLORS.primaryMuted }]}
            >
              <Text style={[styles.keyText, { color: COLORS.primary }]}>
                Enter
              </Text>
            </Pressable>
          </ScrollView>

          {/* Compact native keyboard capture input */}
          <TextInput
            ref={inputRef}
            value={buffer}
            onChangeText={handleTextChange}
            onKeyPress={(e) => handleKeyPress(e.nativeEvent.key)}
            onSubmitEditing={() => sendKeyWithSticky('Enter')}
            autoCapitalize="none"
            autoCorrect={false}
            spellCheck={false}
            blurOnSubmit={false}
            placeholder="Escribir..."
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
    color: COLORS.text,
    fontSize: 12,
  },
});

