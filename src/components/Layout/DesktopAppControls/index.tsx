import Modal from '@app/components/Common/Modal';
import { Transition } from '@app/components/Common/Transition';
import {
  foreseerrPlayerHost,
  PLAYER_SETTINGS_PATH,
  quitApp,
} from '@app/context/foreseerrPlayer';
import globalMessages from '@app/i18n/globalMessages';
import defineMessages from '@app/utils/defineMessages';
import { PlayCircleIcon, PowerIcon } from '@heroicons/react/24/outline';
import { useState } from 'react';
import { useIntl } from 'react-intl';
import { NavLink } from 'react-router';

const messages = defineMessages('components.Layout.DesktopAppControls', {
  quit: 'Quit Foreseerr',
  quitTitle: 'Quit Foreseerr?',
  quitDescription:
    'This closes the desktop app. You can open it again anytime.',
  quitConfirm: 'Quit',
});

type DesktopAppControlsProps = {
  /** `menu` matches the mobile slide-up menu links instead of the sidebar. */
  variant?: 'sidebar' | 'menu';
  onNavigate?: () => void;
};

const DesktopAppControls = ({
  variant = 'sidebar',
  onNavigate,
}: DesktopAppControlsProps) => {
  const intl = useIntl();
  const [showConfirm, setShowConfirm] = useState(false);

  if (!foreseerrPlayerHost()) {
    return null;
  }

  const menu = variant === 'menu';
  const row = menu
    ? 'flex min-h-11 w-full items-center gap-2 rounded-lg px-3 text-sm font-medium'
    : 'flex w-full items-center gap-3 rounded-md px-2 py-2 text-base font-medium leading-6 lg:text-lg';
  const icon = menu ? 'h-5 w-5' : 'h-6 w-6';

  return (
    <div className={menu ? 'mt-4 border-t border-gray-700 pt-2' : 'space-y-2'}>
      <NavLink
        to={PLAYER_SETTINGS_PATH}
        onClick={onNavigate}
        className={({ isActive }) =>
          `${row} transition focus-visible:ring-2 focus-visible:ring-indigo-400 ${isActive ? 'bg-indigo-500/15 text-indigo-200 ring-1 ring-indigo-500/30' : 'text-gray-300 hover:bg-gray-700/60 hover:text-white'}`
        }
      >
        <PlayCircleIcon aria-hidden="true" className={icon} />
        {intl.formatMessage(globalMessages.playerSettings)}
      </NavLink>
      <button
        type="button"
        className={`${row} text-red-400 transition hover:bg-red-600/20 hover:text-red-300 focus:bg-red-600/20 focus:outline-none`}
        data-testid="native-quit-app"
        onClick={() => setShowConfirm(true)}
      >
        <PowerIcon aria-hidden="true" className={icon} />
        {intl.formatMessage(messages.quit)}
      </button>
      <Transition
        as="div"
        enter="transition-opacity duration-300"
        enterFrom="opacity-0"
        enterTo="opacity-100"
        leave="transition-opacity duration-300"
        leaveFrom="opacity-100"
        leaveTo="opacity-0"
        show={showConfirm}
      >
        <Modal
          title={intl.formatMessage(messages.quitTitle)}
          onCancel={() => setShowConfirm(false)}
          onOk={() => {
            setShowConfirm(false);
            void quitApp();
          }}
          okText={intl.formatMessage(messages.quitConfirm)}
          okButtonType="danger"
        >
          {intl.formatMessage(messages.quitDescription)}
        </Modal>
      </Transition>
    </div>
  );
};

export default DesktopAppControls;
