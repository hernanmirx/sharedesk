import { Ionicons } from '@expo/vector-icons';
import { StatusBar } from 'expo-status-bar';
import React, { useState } from 'react';
import {
  ActivityIndicator,
  Pressable,
  StyleSheet,
  Text,
  View,
} from 'react-native';
import { SafeAreaProvider, SafeAreaView } from 'react-native-safe-area-context';
import { ShareDeskProvider, useShareDesk } from './src/context/ShareDeskContext';
import { AddressBookScreen } from './src/screens/AddressBookScreen';
import { ConnectScreen } from './src/screens/ConnectScreen';
import { SettingsScreen } from './src/screens/SettingsScreen';
import { ViewerScreen } from './src/screens/ViewerScreen';
import { COLORS } from './src/theme/colors';

type TabKey = 'connect' | 'devices' | 'settings';

const MainShell: React.FC = () => {
  const { ready, activeSession } = useShareDesk();
  const [tab, setTab] = useState<TabKey>('connect');

  if (!ready) {
    return (
      <View style={styles.splash}>
        <StatusBar style="light" />
        <ActivityIndicator size="large" color={COLORS.primary} />
        <Text style={styles.splashText}>Inicializando identidad Ed25519...</Text>
      </View>
    );
  }

  // Full-screen landscape WebRTC Viewer takes over whenever a session is active
  if (activeSession) {
    return <ViewerScreen />;
  }

  return (
    <SafeAreaView style={styles.safeArea} edges={['top', 'bottom']}>
      <StatusBar style="light" />
      <View style={styles.body}>
        {tab === 'connect' && <ConnectScreen />}
        {tab === 'devices' && <AddressBookScreen />}
        {tab === 'settings' && <SettingsScreen />}
      </View>

      <View style={styles.tabBar}>
        <TabButton
          icon="desktop-outline"
          activeIcon="desktop"
          label="Conectar"
          active={tab === 'connect'}
          onPress={() => setTab('connect')}
        />
        <TabButton
          icon="albums-outline"
          activeIcon="albums"
          label="Equipos"
          active={tab === 'devices'}
          onPress={() => setTab('devices')}
        />
        <TabButton
          icon="settings-outline"
          activeIcon="settings"
          label="Ajustes"
          active={tab === 'settings'}
          onPress={() => setTab('settings')}
        />
      </View>
    </SafeAreaView>
  );
};

interface TabButtonProps {
  icon: keyof typeof Ionicons.glyphMap;
  activeIcon: keyof typeof Ionicons.glyphMap;
  label: string;
  active: boolean;
  onPress: () => void;
}

const TabButton: React.FC<TabButtonProps> = ({
  icon,
  activeIcon,
  label,
  active,
  onPress,
}) => (
  <Pressable onPress={onPress} style={styles.tabItem}>
    <Ionicons
      name={active ? activeIcon : icon}
      size={22}
      color={active ? COLORS.primary : COLORS.textMuted}
    />
    <Text style={[styles.tabLabel, active && styles.tabLabelActive]}>
      {label}
    </Text>
  </Pressable>
);

export default function App() {
  return (
    <SafeAreaProvider>
      <ShareDeskProvider>
        <MainShell />
      </ShareDeskProvider>
    </SafeAreaProvider>
  );
}

const styles = StyleSheet.create({
  safeArea: {
    flex: 1,
    backgroundColor: COLORS.bg,
  },
  body: {
    flex: 1,
  },
  splash: {
    flex: 1,
    backgroundColor: COLORS.bg,
    alignItems: 'center',
    justifyContent: 'center',
    gap: 12,
  },
  splashText: {
    color: COLORS.textSecondary,
    fontSize: 14,
  },
  tabBar: {
    flexDirection: 'row',
    backgroundColor: COLORS.surface,
    borderTopWidth: 1,
    borderColor: COLORS.border,
    paddingTop: 8,
    paddingBottom: 6,
  },
  tabItem: {
    flex: 1,
    alignItems: 'center',
    justifyContent: 'center',
    gap: 3,
  },
  tabLabel: {
    color: COLORS.textMuted,
    fontSize: 11,
    fontWeight: '600',
  },
  tabLabelActive: {
    color: COLORS.primary,
    fontWeight: '700',
  },
});

