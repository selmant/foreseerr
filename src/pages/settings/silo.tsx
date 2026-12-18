import SettingsLayout from '@app/components/Settings/SettingsLayout';
import SettingsSilo from '@app/components/Settings/SettingsSilo';
import useRouteGuard from '@app/hooks/useRouteGuard';
import { Permission } from '@app/hooks/useUser';

const SiloSettingsPage = () => {
  useRouteGuard(Permission.MANAGE_SETTINGS);
  return (
    <SettingsLayout>
      <SettingsSilo />
    </SettingsLayout>
  );
};

export default SiloSettingsPage;
