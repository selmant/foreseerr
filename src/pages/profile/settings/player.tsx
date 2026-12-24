import { PLAYER_SETTINGS_PATH } from '@app/context/foreseerrPlayer';
import { Navigate } from 'react-router';

// Keep bookmarks to the former profile tab working.
const UserSettingsPlayerPage = () => (
  <Navigate to={PLAYER_SETTINGS_PATH} replace />
);

export default UserSettingsPlayerPage;
