import { Ionicons } from '@expo/vector-icons';
import * as Haptics from 'expo-haptics';
import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  GestureResponderEvent,
  LayoutChangeEvent,
  Pressable,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { mapPointToNormalizedVideo } from '../protocol/coordinates';
import { InputMode, MouseButton } from '../protocol/types';
import { COLORS } from '../theme/colors';

interface ViewerTouchSurfaceProps {
  mode: InputMode;
  videoWidth: number;
  videoHeight: number;
  sensitivity: number;
  onMoveAbs: (x: number, y: number) => void;
  onMoveRel: (dx: number, dy: number) => void;
  onMouseButton: (button: MouseButton, pressed: boolean) => void;
  onMouseClick: (button: MouseButton) => void;
  onMouseClickAt: (x: number, y: number, button: MouseButton) => void;
  onMouseWheel: (dx: number, dy: number) => void;
}

const LONG_PRESS_MS = 420;
const DRAG_THRESHOLD_PX = 9;
const DOUBLE_TAP_MS = 300;
const SCROLL_STEP_PX = 16;

export const ViewerTouchSurface: React.FC<ViewerTouchSurfaceProps> = ({
  mode,
  videoWidth,
  videoHeight,
  sensitivity,
  onMoveAbs,
  onMoveRel,
  onMouseButton,
  onMouseClick,
  onMouseClickAt,
  onMouseWheel,
}) => {
  const [layout, setLayout] = useState({ width: 1, height: 1 });
  const [dragLock, setDragLock] = useState(false);
  const [nextTouchRightClick, setNextTouchRightClick] = useState(false);
  const [ripple, setRipple] = useState<{ x: number; y: number; right?: boolean } | null>(
    null,
  );

  // Gesture mutable state
  const startPosRef = useRef({ x: 0, y: 0 });
  const lastPosRef = useRef({ x: 0, y: 0 });
  const startTimeRef = useRef(0);
  const maxTouchesRef = useRef(0);
  const isDraggingRef = useRef(false);
  const longPressFiredRef = useRef(false);
  const longPressTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const scrollAccumRef = useRef({ x: 0, y: 0 });
  const relAccumRef = useRef({ x: 0, y: 0 });
  const lastTapRef = useRef<{ time: number; x: number; y: number }>({
    time: 0,
    x: 0,
    y: 0,
  });

  const clearLongPress = useCallback(() => {
    if (longPressTimerRef.current) {
      clearTimeout(longPressTimerRef.current);
      longPressTimerRef.current = null;
    }
  }, []);

  useEffect(() => {
    return () => {
      clearLongPress();
      if (dragLock) {
        onMouseButton('Left', false);
      }
    };
  }, [clearLongPress, dragLock, onMouseButton]);

  useEffect(() => {
    if (mode !== 'trackpad' && dragLock) {
      onMouseButton('Left', false);
      setDragLock(false);
    }
    if (mode !== 'touch' && nextTouchRightClick) {
      setNextTouchRightClick(false);
    }
  }, [mode, dragLock, nextTouchRightClick, onMouseButton]);

  const showRipple = useCallback((x: number, y: number, right?: boolean) => {
    setRipple({ x, y, right });
    setTimeout(() => {
      setRipple((curr) => (curr && curr.x === x && curr.y === y ? null : curr));
    }, 240);
  }, []);

  const toNormalized = useCallback(
    (px: number, py: number) =>
      mapPointToNormalizedVideo(
        px,
        py,
        layout.width,
        layout.height,
        videoWidth,
        videoHeight,
      ),
    [layout.width, layout.height, videoWidth, videoHeight],
  );

  const handleLayout = (e: LayoutChangeEvent) => {
    const { width, height } = e.nativeEvent.layout;
    setLayout({ width, height });
  };

  const handleResponderGrant = (e: GestureResponderEvent) => {
    const touches = e.nativeEvent.touches;
    const count = Math.max(touches.length, 1);
    const { locationX, locationY } = e.nativeEvent;

    startPosRef.current = { x: locationX, y: locationY };
    lastPosRef.current = { x: locationX, y: locationY };
    startTimeRef.current = Date.now();
    maxTouchesRef.current = count;
    isDraggingRef.current = false;
    longPressFiredRef.current = false;
    scrollAccumRef.current = { x: 0, y: 0 };
    relAccumRef.current = { x: 0, y: 0 };
    clearLongPress();

    if (mode === 'touch' && count === 1) {
      const pt = toNormalized(locationX, locationY);
      onMoveAbs(pt.x, pt.y);

      if (!nextTouchRightClick) {
        const startX = locationX;
        const startY = locationY;
        longPressTimerRef.current = setTimeout(() => {
          if (!isDraggingRef.current && maxTouchesRef.current === 1) {
            longPressFiredRef.current = true;
            void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Medium);
            const lockedPt = toNormalized(startX, startY);
            onMouseClickAt(lockedPt.x, lockedPt.y, 'Right');
            showRipple(startX, startY, true);
          }
        }, LONG_PRESS_MS);
      }
    }
  };

  const handleResponderMove = (e: GestureResponderEvent) => {
    const touches = e.nativeEvent.touches;
    const count = Math.max(touches.length, 1);
    if (count > maxTouchesRef.current) {
      maxTouchesRef.current = count;
      clearLongPress();
    }

    let cx = e.nativeEvent.locationX;
    let cy = e.nativeEvent.locationY;
    if (touches.length >= 2) {
      cx = (touches[0]!.locationX + touches[1]!.locationX) / 2;
      cy = (touches[0]!.locationY + touches[1]!.locationY) / 2;
    }

    const dx = cx - lastPosRef.current.x;
    const dy = cy - lastPosRef.current.y;
    const totalDist = Math.hypot(
      cx - startPosRef.current.x,
      cy - startPosRef.current.y,
    );

    if (totalDist > DRAG_THRESHOLD_PX) {
      clearLongPress();
    }

    // Two-finger scroll in both Touch and Trackpad modes
    if (count >= 2) {
      if (isDraggingRef.current && mode === 'touch') {
        onMouseButton('Left', false);
        isDraggingRef.current = false;
      }
      scrollAccumRef.current.x += dx;
      scrollAccumRef.current.y += dy;

      const stepX = Math.trunc(scrollAccumRef.current.x / SCROLL_STEP_PX);
      const stepY = Math.trunc(scrollAccumRef.current.y / SCROLL_STEP_PX);
      if (stepX !== 0 || stepY !== 0) {
        scrollAccumRef.current.x -= stepX * SCROLL_STEP_PX;
        scrollAccumRef.current.y -= stepY * SCROLL_STEP_PX;
        onMouseWheel(stepX, stepY);
      }
      lastPosRef.current = { x: cx, y: cy };
      return;
    }

    if (longPressFiredRef.current) {
      lastPosRef.current = { x: cx, y: cy };
      return;
    }

    if (mode === 'touch') {
      const pt = toNormalized(cx, cy);
      if (!isDraggingRef.current && totalDist > DRAG_THRESHOLD_PX && !nextTouchRightClick) {
        isDraggingRef.current = true;
        onMouseButton('Left', true);
      }
      if (isDraggingRef.current) {
        onMoveAbs(pt.x, pt.y);
      }
    } else {
      // Trackpad mode: adaptive acceleration + sub-pixel remainder accumulator
      if (totalDist > 4) {
        isDraggingRef.current = true;
      }
      const speed = Math.hypot(dx, dy);
      const accel = speed < 3 ? 0.85 : speed < 10 ? 1.15 : Math.min(2.2, 1.15 + (speed - 10) * 0.05);
      relAccumRef.current.x += dx * sensitivity * accel;
      relAccumRef.current.y += dy * sensitivity * accel;

      const sendDx = Math.trunc(relAccumRef.current.x);
      const sendDy = Math.trunc(relAccumRef.current.y);
      if (sendDx !== 0 || sendDy !== 0) {
        relAccumRef.current.x -= sendDx;
        relAccumRef.current.y -= sendDy;
        onMoveRel(sendDx, sendDy);
      }
    }

    lastPosRef.current = { x: cx, y: cy };
  };

  const handleResponderRelease = (e: GestureResponderEvent) => {
    clearLongPress();
    const { locationX, locationY } = e.nativeEvent;
    const elapsed = Date.now() - startTimeRef.current;

    if (longPressFiredRef.current) {
      longPressFiredRef.current = false;
      return;
    }

    if (mode === 'touch') {
      if (isDraggingRef.current) {
        const pt = toNormalized(locationX, locationY);
        onMoveAbs(pt.x, pt.y);
        onMouseButton('Left', false);
        isDraggingRef.current = false;
        return;
      }

      if (maxTouchesRef.current === 1 && elapsed < 360) {
        const pt = toNormalized(startPosRef.current.x, startPosRef.current.y);
        if (nextTouchRightClick) {
          setNextTouchRightClick(false);
          void Haptics.impactAsync(Haptics.ImpactFeedbackStyle.Light);
          onMouseClickAt(pt.x, pt.y, 'Right');
          showRipple(startPosRef.current.x, startPosRef.current.y, true);
          return;
        }

        const now = Date.now();
        const dt = now - lastTapRef.current.time;
        const dist = Math.hypot(
          locationX - lastTapRef.current.x,
          locationY - lastTapRef.current.y,
        );
        onMouseClickAt(pt.x, pt.y, 'Left');
        showRipple(startPosRef.current.x, startPosRef.current.y, false);

        if (dt <= DOUBLE_TAP_MS && dist < 34) {
          setTimeout(() => onMouseClick('Left'), 65);
          lastTapRef.current = { time: 0, x: 0, y: 0 };
        } else {
          lastTapRef.current = { time: now, x: locationX, y: locationY };
        }
      } else if (maxTouchesRef.current === 2 && elapsed < 280) {
        const pt = toNormalized(startPosRef.current.x, startPosRef.current.y);
        onMouseClickAt(pt.x, pt.y, 'Right');
        showRipple(startPosRef.current.x, startPosRef.current.y, true);
      }
    } else {
      // Trackpad mode tap detection
      if (!isDraggingRef.current && elapsed < 260) {
        if (maxTouchesRef.current === 1) {
          if (dragLock) {
            onMouseButton('Left', false);
            setDragLock(false);
          } else {
            onMouseClick('Left');
          }
        } else if (maxTouchesRef.current >= 2) {
          void Haptics.selectionAsync();
          onMouseClick('Right');
        }
      }
      isDraggingRef.current = false;
    }
  };

  const handleResponderTerminate = () => {
    clearLongPress();
    if (isDraggingRef.current && mode === 'touch') {
      onMouseButton('Left', false);
    }
    isDraggingRef.current = false;
  };

  const toggleDragLock = () => {
    const next = !dragLock;
    setDragLock(next);
    onMouseButton('Left', next);
    void Haptics.selectionAsync();
  };

  return (
    <View style={StyleSheet.absoluteFill} pointerEvents="box-none">
      {/* Main Touch / Trackpad Capture Surface */}
      <View
        style={StyleSheet.absoluteFill}
        onLayout={handleLayout}
        onStartShouldSetResponder={() => true}
        onMoveShouldSetResponder={() => true}
        onResponderGrant={handleResponderGrant}
        onResponderMove={handleResponderMove}
        onResponderRelease={handleResponderRelease}
        onResponderTerminate={handleResponderTerminate}
      >
        {ripple && (
          <View
            pointerEvents="none"
            style={[
              styles.ripple,
              {
                left: ripple.x - 16,
                top: ripple.y - 16,
                borderColor: ripple.right ? COLORS.warning : COLORS.primary,
              },
            ]}
          />
        )}
      </View>

      {/* Direct Touch Mode Quick Right-Click Pill */}
      {mode === 'touch' && (
        <View style={styles.touchQuickDock} pointerEvents="box-none">
          <Pressable
            onPress={() => {
              setNextTouchRightClick((v) => !v);
              void Haptics.selectionAsync();
            }}
            style={[
              styles.touchRightBtn,
              nextTouchRightClick && styles.touchRightBtnArmed,
            ]}
          >
            <Ionicons
              name="menu-outline"
              size={15}
              color={nextTouchRightClick ? COLORS.warning : COLORS.text}
            />
            <Text
              style={[
                styles.mouseBtnText,
                nextTouchRightClick && { color: COLORS.warning },
              ]}
            >
              {nextTouchRightClick ? 'Tocá para Clic Der' : 'Clic Der'}
            </Text>
          </Pressable>
        </View>
      )}

      {/* Trackpad Mode Ergonomic Mouse Button Bar */}
      {mode === 'trackpad' && (
        <View style={styles.trackpadDock} pointerEvents="box-none">
          <View style={styles.trackpadButtons}>
            <Pressable
              onPressIn={() => onMouseButton('Left', true)}
              onPressOut={() => {
                if (!dragLock) onMouseButton('Left', false);
              }}
              style={({ pressed }) => [
                styles.mouseBtn,
                pressed && styles.mouseBtnPressed,
              ]}
            >
              <Text style={styles.mouseBtnText}>Clic Izq</Text>
            </Pressable>

            <Pressable
              onPress={toggleDragLock}
              style={[
                styles.mouseBtnSmall,
                dragLock && styles.mouseBtnActive,
              ]}
            >
              <Text
                style={[
                  styles.mouseBtnText,
                  dragLock && { color: COLORS.primary },
                ]}
              >
                {dragLock ? 'Soltar' : 'Arrastrar'}
              </Text>
            </Pressable>

            <Pressable
              onPress={() => {
                void Haptics.selectionAsync();
                onMouseClick('Right');
              }}
              style={({ pressed }) => [
                styles.mouseBtn,
                pressed && styles.mouseBtnPressed,
              ]}
            >
              <Text style={styles.mouseBtnText}>Clic Der</Text>
            </Pressable>

            <Pressable
              onPress={() => onMouseWheel(0, 3)}
              style={({ pressed }) => [
                styles.wheelBtn,
                pressed && styles.mouseBtnPressed,
              ]}
            >
              <Ionicons name="chevron-up" size={16} color={COLORS.text} />
            </Pressable>

            <Pressable
              onPress={() => onMouseWheel(0, -3)}
              style={({ pressed }) => [
                styles.wheelBtn,
                pressed && styles.mouseBtnPressed,
              ]}
            >
              <Ionicons name="chevron-down" size={16} color={COLORS.text} />
            </Pressable>
          </View>
        </View>
      )}
    </View>
  );
};

const styles = StyleSheet.create({
  ripple: {
    position: 'absolute',
    width: 32,
    height: 32,
    borderRadius: 16,
    borderWidth: 2,
    backgroundColor: 'rgba(56, 189, 248, 0.16)',
  },
  touchQuickDock: {
    position: 'absolute',
    bottom: 14,
    right: 16,
  },
  touchRightBtn: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: 6,
    backgroundColor: COLORS.surfaceGlass,
    borderWidth: 1,
    borderColor: COLORS.borderSubtle,
    borderRadius: 999,
    paddingHorizontal: 14,
    paddingVertical: 9,
  },
  touchRightBtnArmed: {
    borderColor: COLORS.warning,
    backgroundColor: COLORS.warningMuted,
  },
  trackpadDock: {
    position: 'absolute',
    bottom: 14,
    left: 0,
    right: 0,
    alignItems: 'center',
  },
  trackpadButtons: {
    flexDirection: 'row',
    gap: 6,
    backgroundColor: COLORS.surfaceGlass,
    borderWidth: 1,
    borderColor: COLORS.borderSubtle,
    borderRadius: 14,
    padding: 5,
  },
  mouseBtn: {
    minWidth: 78,
    paddingVertical: 9,
    paddingHorizontal: 12,
    borderRadius: 10,
    backgroundColor: COLORS.surfaceElevated,
    alignItems: 'center',
    justifyContent: 'center',
  },
  mouseBtnSmall: {
    paddingVertical: 9,
    paddingHorizontal: 11,
    borderRadius: 10,
    backgroundColor: COLORS.surfaceElevated,
    alignItems: 'center',
    justifyContent: 'center',
  },
  wheelBtn: {
    width: 36,
    paddingVertical: 8,
    borderRadius: 10,
    backgroundColor: COLORS.surfaceElevated,
    alignItems: 'center',
    justifyContent: 'center',
  },
  mouseBtnPressed: {
    backgroundColor: COLORS.primaryMuted,
  },
  mouseBtnActive: {
    backgroundColor: COLORS.primaryMuted,
    borderWidth: 1,
    borderColor: COLORS.primary,
  },
  mouseBtnText: {
    color: COLORS.text,
    fontSize: 12,
    fontWeight: '700',
  },
});
